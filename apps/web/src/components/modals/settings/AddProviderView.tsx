import { useEffect, useRef, useState } from "react";
import { ArrowLeft, Check, ChevronDown, ChevronRight } from "lucide-react";
import {
  DRIVER_DESCRIPTORS,
  type DriverDescriptor,
  type DriverDiscovery,
  type DriverKind,
  type HomeIsolation,
  type ProviderInstance,
} from "@/generated/protocol";
import { normalizeProviderLabel } from "@/lib/driver";
import { useWorkbench } from "@/state/workbenchStore";

type IsolationMode = HomeIsolation["mode"];

function hasHostDefaultForDriver(
  instances: readonly ProviderInstance[],
  driverKind: DriverKind,
): boolean {
  return instances.some((inst) => inst.driver_kind === driverKind && inst.isolation.mode === "host_default");
}

function hasDuplicateLabelForDriver(
  instances: readonly ProviderInstance[],
  driverKind: DriverKind,
  label: string,
): boolean {
  const normalized = normalizeProviderLabel(label);
  return instances.some(
    (inst) => inst.driver_kind === driverKind && normalizeProviderLabel(inst.settings.label) === normalized,
  );
}

function defaultLabelForPreset(instances: readonly ProviderInstance[], preset: DriverDescriptor): string {
  const name = preset.display_name;
  if (!hasDuplicateLabelForDriver(instances, preset.kind, name)) {
    return name;
  }
  for (let suffix = 2; ; suffix += 1) {
    const candidate = `${name} #${suffix}`;
    if (!hasDuplicateLabelForDriver(instances, preset.kind, candidate)) {
      return candidate;
    }
  }
}

function defaultIsolationForPreset(
  instances: readonly ProviderInstance[],
  preset: DriverDescriptor,
): IsolationMode {
  return hasHostDefaultForDriver(instances, preset.kind) ? "managed" : "host_default";
}

function isolationSummaryLabel(mode: IsolationMode): string {
  return mode === "host_default" ? "Host default login" : "Separate isolated account";
}

export function AddProviderView({
  initialDriverKind,
  onBack,
  onAdded,
}: {
  initialDriverKind?: DriverKind;
  onBack: () => void;
  onAdded: (instance: ProviderInstance) => void;
}) {
  const wb = useWorkbench();
  const [discovery, setDiscovery] = useState<DriverDiscovery[]>([]);
  const { discoverDrivers } = wb;
  useEffect(() => {
    let active = true;
    void discoverDrivers().then(
      (results) => { if (active) setDiscovery(results); },
      (err) => { if (active) setError(String(err)); },
    );
    return () => { active = false; };
  }, [discoverDrivers]);
  const initialPreset =
    DRIVER_DESCRIPTORS.find((preset) => preset.kind === initialDriverKind) ?? DRIVER_DESCRIPTORS[0]!;

  const [selectedPreset, setSelectedPreset] = useState(initialPreset);
  const [label, setLabel] = useState(() =>
    defaultLabelForPreset(wb.providerInstances, initialPreset),
  );
  const [labelTouched, setLabelTouched] = useState(false);
  const [isolationMode, setIsolationMode] = useState<IsolationMode>(() =>
    defaultIsolationForPreset(wb.providerInstances, initialPreset),
  );
  const [isolationTouched, setIsolationTouched] = useState(false);
  const [accountOptionsOpen, setAccountOptionsOpen] = useState(false);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const selectPreset = (preset: DriverDescriptor) => {
    if (isSubmitting) return;
    setSelectedPreset(preset);
    if (!labelTouched) {
      setLabel(defaultLabelForPreset(wb.providerInstances, preset));
    }
    if (!isolationTouched) {
      setIsolationMode(defaultIsolationForPreset(wb.providerInstances, preset));
    }
    setError(null);
  };

  const hostDefaultTaken = hasHostDefaultForDriver(wb.providerInstances, selectedPreset.kind);
  const effectiveIsolationMode: IsolationMode =
    hostDefaultTaken && isolationMode === "host_default" ? "managed" : isolationMode;
  const selectedDriverName = selectedPreset.display_name;

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (isSubmitting) return;
    setError(null);

    const trimmedLabel = label.trim();
    if (!trimmedLabel) {
      setError("Enter a display name for this provider.");
      return;
    }
    if (hasDuplicateLabelForDriver(wb.providerInstances, selectedPreset.kind, trimmedLabel)) {
      setError(`A ${selectedDriverName} account named "${trimmedLabel}" already exists.`);
      return;
    }

    setIsSubmitting(true);
    try {
      const created = await wb.addProviderAccount({
        driverKind: selectedPreset.kind,
        label: trimmedLabel,
        isolation: { mode: effectiveIsolationMode },
      });
      if (mountedRef.current) {
        onAdded(created);
      }
    } catch (err) {
      if (mountedRef.current) {
        setError(err instanceof Error ? err.message : "Failed to add provider");
      }
    } finally {
      if (mountedRef.current) {
        setIsSubmitting(false);
      }
    }
  };

  const inputStyle = {
    background: "var(--harn-elevated)",
    border: "1px solid var(--harn-border-strong)",
    color: "var(--harn-fg)",
  };

  return (
    <form onSubmit={(e) => void handleSubmit(e)} className="flex flex-col gap-5">
      <div className="flex items-start gap-2.5">
        <button
          type="button"
          onClick={onBack}
          aria-label="Back to providers"
          className="mt-0.5 inline-flex h-7 w-7 shrink-0 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
          style={{ border: "1px solid var(--harn-border)", color: "var(--harn-fg-2)" }}
        >
          <ArrowLeft size={14} />
        </button>
        <div>
          <h3 className="text-[15px] font-semibold tracking-[-0.015em]" style={{ color: "var(--harn-fg)" }}>
            Add provider
          </h3>
          <p className="mt-0.5 text-[12.5px]" style={{ color: "var(--harn-fg-muted)" }}>
            Pick an agent CLI installed on the harnd host. Health and available models are probed
            automatically.
          </p>
        </div>
      </div>

      <fieldset
        disabled={isSubmitting}
        className="m-0 flex min-w-0 flex-col gap-4 border-0 p-0 disabled:opacity-70"
      >
        {/* Step 1: Agent presets */}
        <div>
          <div className="mb-2 text-[12px] font-medium" style={{ color: "var(--harn-fg-2)" }}>
            Agent CLI
          </div>
          <div className="grid grid-cols-2 gap-2">
            {DRIVER_DESCRIPTORS.map((preset) => {
              const availability = discovery.find((d) => d.driver_kind === preset.kind)?.availability;
              const active = preset.kind === selectedPreset.kind;
              return (
                <button
                  key={preset.kind}
                  type="button"
                  aria-pressed={active}
                  onClick={() => selectPreset(preset)}
                  className="flex cursor-pointer items-start justify-between gap-2 rounded-[8px] px-3 py-2.5 text-left transition-[background-color,border-color] duration-150"
                  style={{
                    background: active ? "var(--harn-elevated-2)" : "var(--harn-elevated)",
                    border: `1px solid ${active ? "var(--harn-fg)" : "var(--harn-border)"}`,
                  }}
                >
                  <div className="min-w-0">
                    <div className="flex items-center gap-1.5">
                      <span
                        className="text-[13px] font-medium"
                        style={{ color: "var(--harn-fg)" }}
                      >
                        {preset.display_name}
                      </span>
                      <span
                        className="harn-mono rounded-[4px] px-1 py-0.5 text-[10px]"
                        style={{
                          background: "var(--harn-canvas)",
                          color: "var(--harn-fg-muted)",
                        }}
                      >
                        {preset.kind}
                      </span>
                    </div>
                    <div
                      className="mt-0.5 text-[11.5px] leading-snug"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      {preset.description}
                      {availability && <span className="mt-1 block text-[11px]">
                        {availability.state === "available" ? `Installed · ${availability.version ?? availability.executable_path}` :
                         availability.state === "error" ? availability.message :
                         <>Not installed · {preset.install.summary} {preset.install.command && <code>{preset.install.command}</code>}</>}
                      </span>}
                    </div>
                  </div>
                  {active && (
                    <Check
                      size={14}
                      className="mt-0.5 shrink-0"
                      style={{ color: "var(--harn-fg)" }}
                    />
                  )}
                </button>
              );
            })}
          </div>
        </div>

        {/* Step 2: Core fields */}
        <div>
          <label
            htmlFor="provider-display-name"
            className="mb-1 block text-[12px]"
            style={{ color: "var(--harn-fg-2)" }}
          >
            Display name
          </label>
          <input
            id="provider-display-name"
            type="text"
            value={label}
            onChange={(e) => {
              setLabelTouched(true);
              setLabel(e.target.value);
            }}
            placeholder="e.g. Codex · Work"
            className="h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
            style={inputStyle}
          />
        </div>

        {/* Step 3: Collapsible account login selector */}
        <div
          className="overflow-hidden rounded-[8px]"
          style={{
            background: "var(--harn-elevated)",
            border: "1px solid var(--harn-border)",
          }}
        >
          <button
            type="button"
            onClick={() => setAccountOptionsOpen((open) => !open)}
            aria-expanded={accountOptionsOpen}
            className="flex w-full cursor-pointer items-center justify-between px-3 py-2 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg)" }}
          >
            <span className="inline-flex items-center gap-1.5 font-medium">
              {accountOptionsOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
              <span>Account login</span>
            </span>
            <span className="text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
              {isolationSummaryLabel(effectiveIsolationMode)}
            </span>
          </button>

          {accountOptionsOpen && (
            <div
              className="flex flex-col gap-2 px-3 py-2.5"
              style={{ borderTop: "1px solid var(--harn-border)" }}
            >
              {(
                [
                  [
                    "host_default",
                    "Use host default login",
                    hostDefaultTaken
                      ? `Already added for ${selectedDriverName}. Remove it first to re-add.`
                      : "Reuses your existing CLI login on this machine.",
                  ],
                  [
                    "managed",
                    "Separate isolated account",
                    "Creates a private account directory inside Harn so logins stay separate.",
                  ],
                ] as const
              ).map(([mode, title, desc]) => {
                const disabled = mode === "host_default" && hostDefaultTaken;
                const selected = effectiveIsolationMode === mode;
                return (
                  <button
                    key={mode}
                    type="button"
                    disabled={disabled}
                    aria-pressed={selected}
                    onClick={() => {
                      setIsolationTouched(true);
                      setIsolationMode(mode);
                    }}
                    className="flex cursor-pointer items-start justify-between gap-2 rounded-[7px] px-2.5 py-2 text-left disabled:cursor-not-allowed disabled:opacity-50"
                    style={{
                      background: selected ? "var(--harn-canvas)" : "transparent",
                      border: `1px solid ${selected ? "var(--harn-fg)" : "var(--harn-border-subtle)"}`,
                    }}
                  >
                    <div>
                      <div className="text-[12.5px] font-medium" style={{ color: "var(--harn-fg)" }}>
                        {title}
                      </div>
                      <div className="text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                        {desc}
                      </div>
                    </div>
                    {selected && (
                      <Check
                        size={13}
                        className="mt-0.5 shrink-0"
                        style={{ color: "var(--harn-fg)" }}
                      />
                    )}
                  </button>
                );
              })}
            </div>
          )}
        </div>
      </fieldset>

      {error && (
        <div role="alert" className="text-[12px]" style={{ color: "var(--harn-error-fg)" }}>
          {error}
        </div>
      )}

      <div className="flex items-center justify-end gap-2 pt-1">
        <button
          type="button"
          onClick={onBack}
          className="h-[32px] cursor-pointer rounded-[7px] px-3 text-[13px] hover:bg-[var(--harn-hover)]"
          style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
        >
          Cancel
        </button>
        <button
          type="submit"
          disabled={isSubmitting}
          className="h-[32px] cursor-pointer rounded-[7px] px-3.5 text-[13px] font-medium disabled:cursor-not-allowed disabled:opacity-60"
          style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
        >
          {isSubmitting ? "Adding..." : "Add provider"}
        </button>
      </div>
    </form>
  );
}
