import { Check, Moon, RefreshCw, Sun } from "lucide-react";
import { formatMemoryMb } from "@/lib/format";
import { useWorkbench } from "@/state/workbenchStore";

const SHORTCUTS: readonly { keys: string; description: string }[] = [
  { keys: "Mod+K", description: "Search & jump (Command Palette)" },
  { keys: "Mod+,", description: "Open or close Settings" },
  { keys: "Mod+J", description: "Jump to next thread needing attention" },
  { keys: "Mod+[", description: "Return to workspace before focus jump" },
  { keys: "Mod+N", description: "Start a new thread in active workspace" },
  { keys: "Mod+Shift+N", description: "New git worktree or workspace" },
  { keys: "Mod+1..9", description: "Switch thread tabs in active workspace" },
  { keys: "Mod+Shift+D", description: "Toggle Changes (Diff) panel" },
  { keys: "Mod+Shift+P", description: "Toggle Preview panel" },
  { keys: "Ctrl+`", description: "Toggle auxiliary Terminal panel" },
  { keys: "Esc × 2", description: "Interrupt active agent turn" },
];

export function GeneralSettingsSection() {
  const wb = useWorkbench();

  return (
    <div className="flex flex-col gap-6">
      <div>
        <h3 className="text-[15px] font-semibold tracking-[-0.015em]" style={{ color: "var(--harn-fg)" }}>
          General
        </h3>
        <p className="mt-0.5 text-[12.5px]" style={{ color: "var(--harn-fg-muted)" }}>
          Workbench appearance and keyboard navigation reference.
        </p>
      </div>

      {/* Appearance */}
      <section className="flex flex-col gap-2.5">
        <div className="text-[12.5px] font-medium" style={{ color: "var(--harn-fg-2)" }}>
          Appearance
        </div>
        <div className="grid grid-cols-2 gap-2.5">
          {(
            [
              {
                id: "dark",
                title: "Dark",
                subtitle: "Obsidian sidebar & calm graphite canvas",
                icon: Moon,
              },
              {
                id: "light",
                title: "Light",
                subtitle: "Crisp stone sidebar & pure white canvas",
                icon: Sun,
              },
            ] as const
          ).map((opt) => {
            const active = wb.theme === opt.id;
            const Icon = opt.icon;
            return (
              <button
                key={opt.id}
                type="button"
                aria-pressed={active}
                onClick={() => wb.setTheme(opt.id)}
                className="flex cursor-pointer items-start justify-between gap-2 rounded-[9px] p-3 text-left transition-[background-color,border-color] duration-150"
                style={{
                  background: active ? "var(--harn-elevated-2)" : "var(--harn-elevated)",
                  border: `1px solid ${active ? "var(--harn-fg)" : "var(--harn-border)"}`,
                }}
              >
                <div className="flex items-start gap-2.5">
                  <span
                    className="inline-flex h-7 w-7 shrink-0 items-center justify-center rounded-[6px]"
                    style={{ background: "var(--harn-canvas)", color: "var(--harn-fg-2)" }}
                  >
                    <Icon size={14} />
                  </span>
                  <div>
                    <div className="text-[13px] font-medium" style={{ color: "var(--harn-fg)" }}>
                      {opt.title}
                    </div>
                    <div className="mt-0.5 text-[11.5px]" style={{ color: "var(--harn-fg-muted)" }}>
                      {opt.subtitle}
                    </div>
                  </div>
                </div>
                {active && <Check size={14} className="shrink-0" style={{ color: "var(--harn-fg)" }} />}
              </button>
            );
          })}
        </div>
      </section>

      {/* Keyboard shortcuts */}
      <section className="flex flex-col gap-2">
        <div className="text-[12.5px] font-medium" style={{ color: "var(--harn-fg-2)" }}>
          Keyboard shortcuts
        </div>
        <div
          className="divide-y overflow-hidden rounded-[9px]"
          style={{
            background: "var(--harn-elevated)",
            border: "1px solid var(--harn-border)",
            borderColor: "var(--harn-border)",
          }}
        >
          {SHORTCUTS.map((item) => (
            <div
              key={item.keys}
              className="flex items-center justify-between gap-4 px-3 py-2 text-[12.5px]"
              style={{ borderColor: "var(--harn-border-subtle)" }}
            >
              <span style={{ color: "var(--harn-fg-2)" }}>{item.description}</span>
              <kbd
                className="harn-mono shrink-0 rounded-[5px] px-1.5 py-0.5 text-[11px]"
                style={{
                  background: "var(--harn-canvas)",
                  border: "1px solid var(--harn-border-strong)",
                  color: "var(--harn-fg)",
                }}
              >
                {item.keys}
              </kbd>
            </div>
          ))}
        </div>
      </section>
    </div>
  );
}

export function DaemonSettingsSection() {
  const wb = useWorkbench();
  const statusBadge =
    wb.connectionState === "connected"
      ? { label: "Connected", dot: "var(--harn-ready)", bg: "var(--harn-ready-bg)", fg: "var(--harn-ready-fg)" }
      : wb.connectionState === "connecting"
        ? {
            label: "Connecting",
            dot: "var(--harn-decision)",
            bg: "var(--harn-decision-bg)",
            fg: "var(--harn-decision-fg)",
          }
        : { label: "Disconnected", dot: "var(--harn-error)", bg: "var(--harn-error-bg)", fg: "var(--harn-error-fg)" };

  const rows: { label: string; value: string; mono?: boolean }[] = [
    { label: "Daemon version", value: wb.hello ? `harnd ${wb.hello.daemon.version}` : "—", mono: true },
    {
      label: "Host platform",
      value: wb.hello ? `${wb.hello.daemon.host_os} / ${wb.hello.daemon.host_arch}` : "—",
      mono: true,
    },
    {
      label: "Transport",
      value:
        wb.transportMode === "mock"
          ? "Mock preview transport"
          : wb.transportEndpoint ?? "WebSocket (/ws)",
      mono: wb.transportMode !== "mock",
    },
    {
      label: "Memory (RSS)",
      value: formatMemoryMb(wb.systemStatus?.memory_rss_bytes),
      mono: true,
    },
    {
      label: "Active turns",
      value: wb.systemStatus ? String(wb.systemStatus.active_turns) : "0",
      mono: true,
    },
    {
      label: "Linux cgroups v2",
      value: !wb.systemStatus ? "—" : wb.systemStatus.cgroup_available === null
        ? "Unsupported"
        : wb.systemStatus.cgroup_available ? "Available" : "Unavailable",
    },
    { label: "Telemetry", value: "Local only · 0 telemetry" },
  ];

  return (
    <div className="flex flex-col gap-5">
      <div className="flex items-start justify-between gap-4">
        <div>
          <h3 className="text-[15px] font-semibold tracking-[-0.015em]" style={{ color: "var(--harn-fg)" }}>
            Daemon
          </h3>
          <p className="mt-0.5 text-[12.5px]" style={{ color: "var(--harn-fg-muted)" }}>
            Local <code className="harn-mono">harnd</code> process health and RPC transport
            diagnostics.
          </p>
        </div>

        <div className="flex items-center gap-2">
          <span
            className="inline-flex items-center gap-1.5 rounded-full px-2.5 py-1 text-[11.5px] font-medium"
            style={{ background: statusBadge.bg, color: statusBadge.fg }}
          >
            <span className="h-1.5 w-1.5 rounded-full" style={{ background: statusBadge.dot }} />
            <span>{statusBadge.label}</span>
          </span>
          <button
            type="button"
            onClick={wb.retryConnection}
            className="inline-flex h-8 cursor-pointer items-center gap-1.5 rounded-[7px] px-2.5 text-[12.5px] font-medium hover:bg-[var(--harn-hover)]"
            style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
          >
            <RefreshCw size={12} />
            <span>Reconnect</span>
          </button>
        </div>
      </div>

      {wb.connectionError && (
        <div
          role="alert"
          className="rounded-[8px] px-3 py-2 text-[12px]"
          style={{
            background: "var(--harn-error-bg)",
            border: "1px solid var(--harn-error-bd)",
            color: "var(--harn-error-fg)",
          }}
        >
          {wb.connectionError}
        </div>
      )}

      <div
        className="divide-y overflow-hidden rounded-[10px]"
        style={{
          background: "var(--harn-elevated)",
          border: "1px solid var(--harn-border)",
        }}
      >
        {rows.map((row) => (
          <div
            key={row.label}
            className="flex items-center justify-between gap-4 px-3.5 py-2.5 text-[12.5px]"
            style={{ borderColor: "var(--harn-border-subtle)" }}
          >
            <span style={{ color: "var(--harn-fg-muted)" }}>{row.label}</span>
            <span
              className={row.mono ? "harn-mono" : ""}
              style={{ color: "var(--harn-fg)" }}
            >
              {row.value}
            </span>
          </div>
        ))}
      </div>
    </div>
  );
}
