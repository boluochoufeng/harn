import { useEffect, useMemo, useRef, useState } from "react";
import { StatusGlyph } from "@/components/ui/StatusGlyph";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";

export function CommandPaletteModal({ onClose }: { onClose: () => void }) {
  const wb = useWorkbench();
  const [query, setQuery] = useState("");
  const inputRef = useRef<HTMLInputElement | null>(null);

  useEffect(() => {
    inputRef.current?.focus();
  }, []);

  const items = useMemo(() => {
    const priority: Record<string, number> = {
      needs_decision: 0,
      error: 1,
      ready: 2,
      running: 3,
      idle: 4,
    };
    const sortedThreads = [...wb.threads].sort(
      (a, b) => (priority[a.status.state] ?? 9) - (priority[b.status.state] ?? 9),
    );

    const list: {
      id: string;
      label: string;
      hint: string;
      statusState?: "idle" | "running" | "needs_decision" | "ready" | "error";
      disabled?: boolean;
      run: () => void;
    }[] = [
      ...sortedThreads.map((t) => {
        const ws = wb.workspaces.find((w) => w.id === t.workspace_id);
        return {
          id: `thr_${t.id}`,
          label: `${t.title} · ${ws?.branch_or_change ?? "ws"}`,
          hint: t.status.state,
          statusState: t.status.state,
          run: () => {
            wb.selectThread(t.workspace_id, t.id, { fromFocusJump: true });
            onClose();
          },
        };
      }),
      {
        id: "act_ssh",
        label: "Connect SSH remote host...",
        hint: "SSH",
        run: () => wb.setActiveModal({ kind: "ssh_hub" }),
      },
      {
        id: "act_add_proj",
        label: "Add project...",
        hint: "+",
        run: () => wb.setActiveModal({ kind: "add_project", environmentId: "local" }),
      },
      {
        id: "act_settings",
        label: "Open Settings...",
        hint: "⌘,",
        run: () => wb.setActiveModal({ kind: "settings", tab: "general" }),
      },
      {
        id: "act_providers",
        label: "Manage Providers & Accounts...",
        hint: "Providers",
        run: () => wb.setActiveModal({ kind: "settings", tab: "providers" }),
      },
      {
        id: "act_add_acct",
        label: "Add provider account...",
        hint: "Providers",
        run: () => wb.setActiveModal({ kind: "settings", tab: "providers", addingProvider: true }),
      },
      ...(wb.activeThread
        ? [
            {
              id: "act_handoff",
              label: `Hand Off "${wb.activeThread.title}" to another agent...`,
              hint: "/handoff",
              run: () =>
                wb.setActiveModal({
                  kind: "hand_off",
                  threadId: wb.activeThread!.id,
                }),
            },
          ]
        : []),
      {
        id: "act_diff",
        label: "Toggle Changes (Diff)",
        hint: "⌘⇧D",
        run: () => {
          wb.toggleInspector("diff");
          onClose();
        },
      },
      {
        id: "act_terminal",
        label: "Toggle Terminal",
        hint: "⌃`",
        run: () => {
          wb.toggleAuxShell();
          onClose();
        },
      },
      {
        id: "act_preview",
        label: "Toggle Preview",
        hint: "⌘⇧P",
        run: () => {
          wb.toggleInspector("preview");
          onClose();
        },
      },
      {
        id: "act_theme",
        label: `Switch to ${wb.theme === "dark" ? "Light" : "Dark"} theme`,
        hint: "Theme",
        run: () => {
          wb.toggleTheme();
          onClose();
        },
      },
    ];

    const thread = wb.activeThread;
    const project = wb.projects.find((p) => p.id === wb.activeWorkspace?.project_id);
    const env = wb.environments.find((e) => e.id === project?.environment_id);
    if (!wb.composingNewThread && thread && wb.connectionState === "connected" && env?.status !== "reconnecting") {
      const { blocker } = wb.getThreadDeleteState(thread.id);
      list.push({
        id: "act_delete_thread",
        label: `Delete "${thread.title}"...`,
        hint: blocker ?? "Thread",
        disabled: Boolean(blocker),
        run: () => wb.setActiveModal({ kind: "delete_thread", threadId: thread.id }),
      });
    }

    const q = query.trim().toLowerCase();
    return q
      ? list.filter((i) => i.label.toLowerCase().includes(q) || i.hint.toLowerCase().includes(q))
      : list;
  }, [wb, query, onClose]);

  return (
    <ModalShell title="Search & Jump" maxWidth="470px" onClose={onClose}>
      <input
        ref={inputRef}
        type="text"
        value={query}
        onChange={(e) => setQuery(e.target.value)}
        placeholder="Jump to thread, branch, SSH host, or action..."
        className="h-9 w-full rounded-[8px] px-3 text-[14px] outline-none"
        style={{
          background: "var(--harn-elevated)",
          border: "1px solid var(--harn-border-strong)",
          color: "var(--harn-fg)",
        }}
      />
      <div className="harn-scroll flex max-h-[300px] flex-col gap-0.5 overflow-y-auto">
        {items.map((item) => (
          <button
            key={item.id}
            type="button"
            disabled={item.disabled}
            title={item.disabled ? item.hint : undefined}
            onClick={item.run}
            className="flex w-full disabled:opacity-50 disabled:cursor-default cursor-pointer items-center justify-between rounded-[7px] px-2.5 py-2 text-left text-[13px] transition-[background-color] duration-150 enabled:hover:bg-[var(--harn-hover)]"
            style={{ color: "var(--harn-fg)" }}
          >
            <span className="inline-flex min-w-0 items-center gap-2">
              {item.statusState && <StatusGlyph state={item.statusState} />}
              <span className="truncate">{item.label}</span>
            </span>
            <span
              className="harn-mono ml-2 max-w-[55%] truncate shrink-0 rounded-[4px] px-1.5 py-0.5 text-[11px]"
              style={{
                border: "1px solid var(--harn-border)",
                color: "var(--harn-fg-muted)",
              }}
            >
              {item.hint}
            </span>
          </button>
        ))}
        {items.length === 0 && (
          <div className="py-6 text-center text-[13px]" style={{ color: "var(--harn-fg-muted)" }}>
            No matching commands or threads.
          </div>
        )}
      </div>
    </ModalShell>
  );
}
