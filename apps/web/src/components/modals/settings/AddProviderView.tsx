import { useEffect, useRef, useState } from "react";
import { ArrowLeft, Check, ChevronDown, ChevronRight, FolderOpen } from "lucide-react";
import type { DriverKind, HomeIsolation, ProviderInstance } from "@/generated/protocol";
import { driverDisplayName } from "@/lib/driver";
import { DirectoryPicker } from "@/components/ui/DirectoryPicker";
import { useWorkbench } from "@/state/workbenchStore";

interface AgentPreset {
  driverKind: DriverKind;
  description: string;
}

const AGENT_PRESETS: readonly AgentPreset[] = [
  { driverKind: "codex", description: "OpenAI Codex app-server with quota tracking" },
  { driverKind: "agy", description: "Antigravity CLI with quota tracking" },
  { driverKind: "qwen", description: "Qwen Code CLI" },
  { driverKind: "cursor", description: "Cursor Agent CLI (cursor-agent)" },
];

type IsolationMode = "host_default" | "managed" | "custom";

function countMatchingInstances(instances: readonly ProviderInstance[], preset: AgentPreset): number {
  return instances.filter((inst) => inst.driver_kind === preset.driverKind).length;
}

function defaultLabelForPreset(instances: readonly ProviderInstance[], preset: AgentPreset): string {
  const name = driverDisplayName(preset.driverKind);
  const existingCount = countMatchingInstances(instances, preset);
  return existingCount === 0 ? name : `${name} #${existingCount + 1}`;
}

function defaultIsolationForPreset(
  instances: readonly ProviderInstance[],
  preset: AgentPreset,
): IsolationMode {
  return countMatchingInstances(instances, preset) === 0 ? "host_default" : "managed";
}

function isolationSummaryLabel(mode: IsolationMode): string {
  switch (mode) {
    case "host_default":
      return "Host default login";
    case "managed":
      return "Managed isolated home";
    case "custom":
      return "Custom home directory";
  }
}

export function AddProviderView({
  onBack,
  onAdded,
}: {
  onBack: () => void;
  onAdded: (instance: ProviderInstance) => void;
}) {
  const wb = useWorkbench();
  const initialPreset = AGENT_PRESETS[0]!;

  const [selectedPreset, setSelectedPreset] = useState(initialPreset);
  const [label, setLabel] = useState(() =>
    defaultLabelForPreset(wb.providerInstances, initialPreset),
  );
  const [labelTouched, setLabelTouched] = useState(false);
  const [isolationMode, setIsolationMode] = useState<IsolationMode>(() =>
    defaultIsolationForPreset(wb.providerInstances, initialPreset),
  );
  const [isolationTouched, setIsolationTouched] = useState(false);
  const [customPath, setCustomPath] = useState("");
  const [advancedOpen, setAdvancedOpen] = useState(false);
  const [pickerOpen, setPickerOpen] = useState(false);
  const [isSubmitting, setIsSubmitting] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const mountedRef = useRef(true);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const selectPreset = (preset: AgentPreset) => {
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

  const handleSubmit = async (e: React.FormEvent) => {
    e.preventDefault();
    if (isSubmitting) return;
    setError(null);

    const trimmedLabel = label.trim();
    if (!trimmedLabel) {
      setError("Enter a display name for this provider.");
      return;
    }

    if (isolationMode === "custom" && !customPath.trim()) {
      setError("Enter or browse to an absolute credential home directory.");
      return;
    }

    const isolation: HomeIsolation =
      isolationMode === "custom"
        ? { mode: "custom", path: customPath.trim() }
        : { mode: isolationMode };

    setPickerOpen(false);
    setIsSubmitting(true);
    try {
      const created = await wb.addProviderAccount({
        driverKind: selectedPreset.driverKind,
        label: trimmedLabel,
        isolation,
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
            {AGENT_PRESETS.map((preset) => {
              const active = preset.driverKind === selectedPreset.driverKind;
              return (
                <button
                  key={preset.driverKind}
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
                        {driverDisplayName(preset.driverKind)}
                      </span>
                      <span
                        className="harn-mono rounded-[4px] px-1 py-0.5 text-[10px]"
                        style={{
                          background: "var(--harn-canvas)",
                          color: "var(--harn-fg-muted)",
                        }}
                      >
                        {preset.driverKind}
                      </span>
                    </div>
                    <div
                      className="mt-0.5 text-[11.5px] leading-snug"
                      style={{ color: "var(--harn-fg-muted)" }}
                    >
                      {preset.description}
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

        {/* Step 3: Collapsible Advanced isolation */}
        <div
          className="overflow-hidden rounded-[8px]"
          style={{
            background: "var(--harn-elevated)",
            border: "1px solid var(--harn-border)",
          }}
        >
          <button
            type="button"
            onClick={() => setAdvancedOpen((open) => !open)}
            aria-expanded={advancedOpen}
            className="flex w-full cursor-pointer items-center justify-between px-3 py-2 text-left text-[12.5px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg)" }}
          >
            <span className="inline-flex items-center gap-1.5 font-medium">
              {advancedOpen ? <ChevronDown size={13} /> : <ChevronRight size={13} />}
              <span>Advanced · Credential isolation</span>
            </span>
            <span className="text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
              {isolationSummaryLabel(isolationMode)}
            </span>
          </button>

          {advancedOpen && (
            <div
              className="flex flex-col gap-2 px-3 py-2.5"
              style={{ borderTop: "1px solid var(--harn-border)" }}
            >
              {(
                [
                  [
                    "host_default",
                    "Inherit host default login",
                    "Reuses your existing CLI login on this machine without extra setup.",
                  ],
                  [
                    "managed",
                    "Managed isolated home",
                    "Creates an isolated credential directory inside Harn for multi-account use.",
                  ],
                  [
                    "custom",
                    "Custom home directory",
                    "Point to an existing absolute CODEX_HOME or credential folder.",
                  ],
                ] as const
              ).map(([mode, title, desc]) => {
                const selected = isolationMode === mode;
                return (
                  <button
                    key={mode}
                    type="button"
                    aria-pressed={selected}
                    onClick={() => {
                      setIsolationTouched(true);
                      setIsolationMode(mode);
                      if (mode !== "custom") setPickerOpen(false);
                    }}
                    className="flex cursor-pointer items-start justify-between gap-2 rounded-[7px] px-2.5 py-2 text-left"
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

              {isolationMode === "custom" && (
                <div className="pt-1">
                  <label
                    htmlFor="provider-custom-home"
                    className="mb-1 block text-[12px]"
                    style={{ color: "var(--harn-fg-2)" }}
                  >
                    Custom credential home path
                  </label>
                  <div className="flex gap-2">
                    <input
                      id="provider-custom-home"
                      type="text"
                      value={customPath}
                      onChange={(e) => setCustomPath(e.target.value)}
                      placeholder="/absolute/path/to/home"
                      className="harn-mono h-8 min-w-0 flex-1 rounded-[7px] px-2.5 text-[12.5px] outline-none"
                      style={{
                        background: "var(--harn-canvas)",
                        border: "1px solid var(--harn-border-strong)",
                        color: "var(--harn-fg)",
                      }}
                    />
                    <button
                      type="button"
                      onClick={() => setPickerOpen((open) => !open)}
                      aria-expanded={pickerOpen}
                      className="inline-flex h-8 shrink-0 cursor-pointer items-center gap-1.5 rounded-[7px] px-2.5 text-[12px] font-medium hover:bg-[var(--harn-hover)]"
                      style={{
                        background: pickerOpen ? "var(--harn-hover)" : "var(--harn-canvas)",
                        border: "1px solid var(--harn-border-strong)",
                        color: "var(--harn-fg)",
                      }}
                    >
                      <FolderOpen size={13} />
                      <span>Browse</span>
                    </button>
                  </div>
                  {pickerOpen && (
                    <div className="mt-2">
                      <DirectoryPicker
                        initialPath={customPath}
                        onSelect={(selected) => {
                          setCustomPath(selected);
                          setPickerOpen(false);
                          setError(null);
                        }}
                        onClose={() => setPickerOpen(false)}
                      />
                    </div>
                  )}
                </div>
              )}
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
