import { useEffect, useRef } from "react";
import { ChevronUp, RefreshCw, Settings } from "lucide-react";
import { ModelQuotaGroups } from "@/components/ui/ModelQuotaGroups";
import { formatCountdown } from "@/lib/format";
import { isRateLimited } from "@/lib/driver";
import { useWorkbench } from "@/state/workbenchStore";

export function QuotaHud() {
  const wb = useWorkbench();
  const popoverRef = useRef<HTMLDivElement | null>(null);
  const triggerRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (!wb.quotaPopoverOpen) return;
    const onPointerDown = (e: MouseEvent) => {
      const target = e.target as Node;
      if (
        popoverRef.current &&
        !popoverRef.current.contains(target) &&
        triggerRef.current &&
        !triggerRef.current.contains(target)
      ) {
        wb.setQuotaPopoverOpen(false);
      }
    };
    document.addEventListener("mousedown", onPointerDown);
    return () => document.removeEventListener("mousedown", onPointerDown);
  }, [wb.quotaPopoverOpen, wb]);

  const activeThreadInst = wb.providerInstances.find(
    (i) => i.id === wb.activeThread?.provider_instance_id,
  );
  const hudInstance =
    (activeThreadInst && wb.quotasById[activeThreadInst.id]?.snapshot ? activeThreadInst : null) ??
    wb.providerInstances.find((i) => wb.quotasById[i.id]?.snapshot) ??
    activeThreadInst ??
    wb.providerInstances[0];
  const primaryWindow = hudInstance && wb.quotasById[hudInstance.id]?.snapshot?.buckets[0]?.primary;
  const anyAttention = wb.providerInstances.some((inst) => {
    const h = wb.providerHealthById[inst.id]?.health;
    const isLimited = isRateLimited(wb.quotasById[inst.id]?.state);
    const isUnavailable = h?.state === "unavailable";
    const isUnauth = h?.state === "healthy" && h.auth.state === "unauthenticated";
    return isLimited || isUnavailable || isUnauth;
  });

  const quotaInstances = wb.providerInstances.filter((inst) =>
    isRateLimited(wb.quotasById[inst.id]?.state) ||
    wb.quotasById[inst.id]?.snapshot?.model_groups?.length ||
    (wb.quotasById[inst.id]?.snapshot?.buckets ?? []).some((b) => Boolean(b.primary || b.secondary)),
  );

  return (
    <>
      <div
        className="flex items-stretch gap-1.5 px-2.5 py-2.5"
        style={{ borderTop: "1px solid var(--harn-border)" }}
      >
        <button
          ref={triggerRef}
          type="button"
          onClick={() => wb.setQuotaPopoverOpen(!wb.quotaPopoverOpen)}
          aria-expanded={wb.quotaPopoverOpen}
          title="Quota overview"
          className="flex min-w-0 flex-1 cursor-pointer flex-col justify-center gap-1.5 rounded-[8px] px-2.5 py-2 text-left transition-[border-color,background-color] duration-150"
          style={{
            background: "var(--harn-elevated)",
            border: `1px solid ${wb.quotaPopoverOpen ? "var(--harn-border-strong)" : "var(--harn-border)"}`,
          }}
        >
          <div className="flex items-center justify-between gap-1.5 text-[12px]">
            <span
              className="inline-flex min-w-0 items-center gap-1.5 font-medium"
              style={{ color: "var(--harn-fg)" }}
            >
              <span className="truncate">{hudInstance?.settings.label ?? "Providers"}</span>
              {anyAttention && (
                <span
                  className="h-1.5 w-1.5 shrink-0 rounded-full"
                  style={{ background: "var(--harn-decision)" }}
                />
              )}
            </span>
            <span
              className="harn-mono inline-flex shrink-0 items-center gap-1 text-[11px]"
              style={{ color: "var(--harn-fg-2)" }}
            >
              {primaryWindow
                ? `${Math.round(primaryWindow.used_percent)}%`
                : String(wb.providerInstances.length)}
              <ChevronUp
                size={12}
                style={{
                  transform: wb.quotaPopoverOpen ? "rotate(180deg)" : "none",
                  transition: "transform 150ms var(--harn-ease)",
                }}
              />
            </span>
          </div>

          {primaryWindow && (
            <div
              className="h-1 w-full overflow-hidden rounded-full"
              style={{ background: "var(--harn-border-strong)" }}
            >
              <div
                className="h-full rounded-full"
                style={{
                  width: `${Math.min(100, primaryWindow.used_percent)}%`,
                  background:
                    primaryWindow.used_percent >= 95 ? "var(--harn-error)" : "var(--harn-fg)",
                }}
              />
            </div>
          )}
        </button>

        <button
          type="button"
          onClick={() => {
            wb.setQuotaPopoverOpen(false);
            wb.setActiveModal({ kind: "settings", tab: "providers" });
          }}
          aria-label="Settings"
          title="Settings (Mod+,)"
          className="inline-flex w-9 shrink-0 cursor-pointer items-center justify-center rounded-[8px] transition-[background-color,border-color,color] duration-150 hover:bg-[var(--harn-hover)]"
          style={{
            background: "var(--harn-elevated)",
            border: "1px solid var(--harn-border)",
            color: "var(--harn-fg-2)",
          }}
        >
          <Settings size={15} />
        </button>
      </div>

      {wb.quotaPopoverOpen && (
        <div
          ref={popoverRef}
          role="dialog"
          aria-label="Quota"
          className="absolute bottom-[68px] left-2.5 z-40 flex w-[288px] flex-col gap-2.5 rounded-[10px] p-3"
          style={{
            background: "var(--harn-canvas)",
            border: "1px solid var(--harn-border-strong)",
            boxShadow: "var(--harn-popover-shadow)",
          }}
        >
          <div className="flex items-center justify-between">
            <span className="text-[13px] font-semibold" style={{ color: "var(--harn-fg)" }}>
              Quota
            </span>
            <button
              type="button"
              onClick={() => void wb.refreshQuotas()}
              className="inline-flex h-6 cursor-pointer items-center gap-1 rounded-[5px] px-2 text-[11.5px] hover:bg-[var(--harn-hover)]"
              style={{ color: "var(--harn-fg-2)" }}
            >
              <RefreshCw size={11} />
              <span>Refresh</span>
            </button>
          </div>

          <div className="harn-scroll flex max-h-[260px] flex-col gap-2 overflow-y-auto">
            {wb.providerInstances.length === 0 ? (
              <div className="py-2 text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
                No providers configured yet.
              </div>
            ) : quotaInstances.length === 0 ? (
              <div className="py-1.5 text-[12px]" style={{ color: "var(--harn-fg-muted)" }}>
                {wb.providerInstances.length} provider(s) configured. None currently report quota
                windows.
              </div>
            ) : (
              quotaInstances.map((inst) => {
                const bucket = wb.quotasById[inst.id]?.snapshot?.buckets.find((b) =>
                  Boolean(b.primary || b.secondary),
                );
                const isLimited = isRateLimited(wb.quotasById[inst.id]?.state);

                return (
                  <div
                    key={inst.id}
                    className="flex flex-col gap-1.5 rounded-[7px] p-2.5"
                    style={{
                      background: "var(--harn-elevated)",
                      border: "1px solid var(--harn-border-subtle)",
                    }}
                  >
                    <div className="flex items-center justify-between gap-2 text-[12px]">
                      <span className="truncate font-medium" style={{ color: "var(--harn-fg)" }}>
                        {inst.settings.label}
                      </span>
                      <span
                        className="h-1.5 w-1.5 shrink-0 rounded-full"
                        style={{
                          background: isLimited ? "var(--harn-error)" : "var(--harn-ready)",
                        }}
                      />
                    </div>

                    <ModelQuotaGroups groups={wb.quotasById[inst.id]?.snapshot?.model_groups} />
                    {bucket?.primary && (
                      <div
                        className="flex items-center justify-between gap-2 text-[11px]"
                        style={{ color: "var(--harn-fg-2)" }}
                      >
                        <span style={{ color: "var(--harn-fg-muted)" }}>5h</span>
                        <div
                          className="h-1 flex-1 overflow-hidden rounded-full"
                          style={{ background: "var(--harn-border-strong)" }}
                        >
                          <div
                            className="h-full rounded-full"
                            style={{
                              width: `${Math.min(100, bucket.primary.used_percent)}%`,
                              background: isLimited ? "var(--harn-error)" : "var(--harn-fg)",
                            }}
                          />
                        </div>
                        <span className="harn-mono">
                          {Math.round(bucket.primary.used_percent)}% ·{" "}
                          {formatCountdown(bucket.primary.resets_at_ms)}
                        </span>
                      </div>
                    )}

                    {bucket?.secondary && (
                      <div
                        className="flex items-center justify-between gap-2 text-[11px]"
                        style={{ color: "var(--harn-fg-2)" }}
                      >
                        <span style={{ color: "var(--harn-fg-muted)" }}>7d</span>
                        <div
                          className="h-1 flex-1 overflow-hidden rounded-full"
                          style={{ background: "var(--harn-border-strong)" }}
                        >
                          <div
                            className="h-full rounded-full"
                            style={{
                              width: `${Math.min(100, bucket.secondary.used_percent)}%`,
                              background: "var(--harn-fg)",
                            }}
                          />
                        </div>
                        <span className="harn-mono">
                          {Math.round(bucket.secondary.used_percent)}% ·{" "}
                          {formatCountdown(bucket.secondary.resets_at_ms)}
                        </span>
                      </div>
                    )}
                  </div>
                );
              })
            )}
          </div>

          <button
            type="button"
            onClick={() => {
              wb.setQuotaPopoverOpen(false);
              wb.setActiveModal({ kind: "settings", tab: "providers" });
            }}
            className="h-7 w-full cursor-pointer rounded-[6px] text-[12px] font-medium hover:bg-[var(--harn-hover)]"
            style={{
              border: "1px solid var(--harn-border-strong)",
              color: "var(--harn-fg)",
            }}
          >
            Manage providers...
          </button>
        </div>
      )}
    </>
  );
}
