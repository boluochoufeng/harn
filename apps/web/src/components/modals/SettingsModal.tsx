import { useEffect, useRef, useState } from "react";
import { Activity, Bot, Cpu, SlidersHorizontal, X } from "lucide-react";
import { isQuotaAvailabilityRateLimited } from "@/lib/driver";
import { useWorkbench, type SettingsTab } from "@/state/workbenchStore";
import {
  DaemonSettingsSection,
  GeneralSettingsSection,
} from "./settings/GeneralAndDaemonSections";
import { ProvidersSettingsSection } from "./settings/ProvidersSettingsSection";
import { WorkersSettingsSection } from "./settings/WorkersSettingsSection";

const NAV_ITEMS: readonly {
  id: SettingsTab;
  label: string;
  icon: typeof Cpu;
}[] = [
  { id: "providers", label: "Providers", icon: Cpu },
  { id: "workers", label: "Workers", icon: Bot },
  { id: "general", label: "General", icon: SlidersHorizontal },
  { id: "daemon", label: "Daemon", icon: Activity },
];

const FOCUSABLE_SELECTOR =
  'button:not([disabled]), input:not([disabled]), select:not([disabled]), textarea:not([disabled]), a[href], [tabindex]:not([tabindex="-1"])';

function getVisibleFocusables(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE_SELECTOR)).filter(
    (el) => !el.closest("[hidden]"),
  );
}

export function SettingsModal({
  initialTab = "providers",
  initialAddingProvider = false,
  onClose,
}: {
  initialTab?: SettingsTab;
  initialAddingProvider?: boolean;
  onClose: () => void;
}) {
  const wb = useWorkbench();
  const [activeTab, setActiveTab] = useState<SettingsTab>(initialTab);
  const [addingProvider, setAddingProvider] = useState(initialAddingProvider);
  const dialogRef = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const previous =
      document.activeElement instanceof HTMLElement ? document.activeElement : null;
    dialogRef.current?.focus();
    return () => {
      if (previous && document.contains(previous)) {
        previous.focus();
      }
    };
  }, []);

  const anyProviderAttention = wb.providerInstances.some((inst) => {
    const h = wb.providerHealthById[inst.id]?.health;
    const isLimited = isQuotaAvailabilityRateLimited(inst.quota_availability);
    const isUnavailable = h?.state === "unavailable";
    const isUnauth = h?.state === "healthy" && h.auth.state === "unauthenticated";
    return isLimited || isUnavailable || isUnauth;
  });

  const handleDialogKeyDown = (e: React.KeyboardEvent<HTMLDivElement>) => {
    if (e.key !== "Tab" || !dialogRef.current) return;
    const focusables = getVisibleFocusables(dialogRef.current);
    if (focusables.length === 0) {
      e.preventDefault();
      dialogRef.current.focus();
      return;
    }
    const first = focusables[0]!;
    const last = focusables[focusables.length - 1]!;
    const active = document.activeElement;
    if (e.shiftKey) {
      if (active === dialogRef.current || active === first || !dialogRef.current.contains(active)) {
        e.preventDefault();
        last.focus();
      }
    } else if (active === dialogRef.current || active === last || !dialogRef.current.contains(active)) {
      e.preventDefault();
      first.focus();
    }
  };

  return (
    <div
      role="dialog"
      aria-modal="true"
      aria-label="Settings"
      onClick={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
      className="fixed inset-0 z-50 flex items-center justify-center p-4"
      style={{ background: "var(--harn-scrim)" }}
    >
      <div
        ref={dialogRef}
        tabIndex={-1}
        onKeyDown={handleDialogKeyDown}
        className="flex h-[min(600px,84vh)] w-full max-w-[820px] overflow-hidden rounded-[12px] outline-none"
        style={{
          background: "var(--harn-canvas)",
          border: "1px solid var(--harn-border-strong)",
          boxShadow: "var(--harn-popover-shadow)",
        }}
      >
        {/* Left Navigation Rail */}
        <aside
          className="flex w-[192px] shrink-0 flex-col justify-between p-3 select-none"
          style={{
            background: "var(--harn-sidebar)",
            borderRight: "1px solid var(--harn-border)",
          }}
        >
          <div className="flex flex-col gap-3">
            <h2
              className="px-2 pt-0.5 text-[14px] font-semibold tracking-[-0.02em]"
              style={{ color: "var(--harn-fg)" }}
            >
              Settings
            </h2>

            <nav
              role="tablist"
              aria-label="Settings sections"
              aria-orientation="vertical"
              className="flex flex-col gap-0.5"
            >
              {NAV_ITEMS.map((item) => {
                const Icon = item.icon;
                const active = activeTab === item.id;
                return (
                  <button
                    key={item.id}
                    type="button"
                    role="tab"
                    aria-selected={active}
                    onClick={() => setActiveTab(item.id)}
                    className="flex cursor-pointer items-center justify-between gap-2 rounded-[7px] px-2.5 py-1.5 text-left text-[13px] font-medium transition-[background-color,color] duration-150 hover:bg-[var(--harn-hover)]"
                    style={{
                      background: active ? "var(--harn-active)" : "transparent",
                      color: active ? "var(--harn-fg)" : "var(--harn-fg-2)",
                    }}
                  >
                    <span className="inline-flex items-center gap-2">
                      <Icon size={14} aria-hidden="true" />
                      <span>{item.label}</span>
                    </span>

                    {item.id === "providers" && (
                      <span className="inline-flex items-center gap-1.5">
                        {anyProviderAttention && (
                          <span
                            className="h-1.5 w-1.5 rounded-full"
                            style={{ background: "var(--harn-decision)" }}
                          />
                        )}
                        <span
                          className="harn-mono text-[11px]"
                          style={{ color: "var(--harn-fg-muted)" }}
                        >
                          {wb.providerInstances.length}
                        </span>
                      </span>
                    )}

                    {item.id === "daemon" && (
                      <span
                        className="h-1.5 w-1.5 rounded-full"
                        style={{
                          background:
                            wb.connectionState === "connected"
                              ? "var(--harn-ready)"
                              : wb.connectionState === "connecting"
                                ? "var(--harn-decision)"
                                : "var(--harn-error)",
                        }}
                      />
                    )}
                  </button>
                );
              })}
            </nav>
          </div>

          <div className="harn-mono px-2 text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
            harnd {wb.hello?.daemon.version ?? "0.1.0"}
          </div>
        </aside>

        {/* Right Content Canvas */}
        <div className="relative flex min-w-0 flex-1 flex-col">
          <button
            type="button"
            onClick={onClose}
            aria-label="Close modal"
            className="absolute right-3.5 top-3.5 z-10 inline-flex h-7 w-7 cursor-pointer items-center justify-center rounded-[6px] hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg-muted)" }}
          >
            <X size={15} />
          </button>

          <div className="harn-scroll flex-1 overflow-y-auto px-6 py-5 pr-12">
            {/* Keep Providers mounted across tab switches to preserve drafts, probe locks, and completion navigation. */}
            <div hidden={activeTab !== "providers"}>
              <ProvidersSettingsSection
                adding={addingProvider}
                onSetAdding={setAddingProvider}
              />
            </div>
            {activeTab === "workers" && (
              <WorkersSettingsSection onOpenProviders={() => setActiveTab("providers")} />
            )}
            {activeTab === "general" && <GeneralSettingsSection />}
            {activeTab === "daemon" && <DaemonSettingsSection />}
          </div>
        </div>
      </div>
    </div>
  );
}
