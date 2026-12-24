import { useState } from "react";
import { Check } from "lucide-react";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";

export function HandOffModal({
  threadId,
  prefillProviderId,
  prefillInstruction,
  onClose,
}: {
  threadId: string;
  prefillProviderId?: string;
  prefillInstruction?: string;
  onClose: () => void;
}) {
  const wb = useWorkbench();
  const srcThread = wb.threads.find((t) => t.id === threadId);
  const srcWs = wb.workspaces.find((w) => w.id === srcThread?.workspace_id);
  const availableProviders = wb.providerInstances.filter((inst) => {
    const h = wb.providerHealthById[inst.id]?.health;
    return !(h?.state === "healthy" && h.auth.state === "unauthenticated");
  });

  const [targetProviderId, setTargetProviderId] = useState(
    (prefillProviderId && availableProviders.some((p) => p.id === prefillProviderId)
      ? prefillProviderId
      : undefined) ??
      availableProviders.find((p) => p.id !== srcThread?.provider_instance_id)?.id ??
      availableProviders[0]?.id ??
      "",
  );
  const [destination, setDestination] = useState<"current_workspace_tab" | "new_child_worktree">(
    "current_workspace_tab",
  );
  const [childBranch, setChildBranch] = useState(
    `${srcWs?.branch_or_change ?? "feat"}-handoff`,
  );
  const [instruction, setInstruction] = useState(prefillInstruction ?? "");
  const [error, setError] = useState<string | null>(null);

  if (!srcThread) return null;

  const targetHealth = wb.providerHealthById[targetProviderId]?.health;
  const health = targetHealth?.state === "healthy" ? targetHealth : undefined;
  const resetModeLabel =
    health?.allowed_permission_modes.find((mode) => mode.id === health.default_permission_mode)?.label ||
    health?.default_permission_mode ||
    "provider default";

  const handleConfirm = async (e: React.FormEvent) => {
    e.preventDefault();
    setError(null);
    try {
      await wb.handOffThread({
        sourceThreadId: srcThread.id,
        targetProviderInstanceId: targetProviderId,
        destination,
        childBranchName: destination === "new_child_worktree" ? childBranch : undefined,
        instruction,
      });
      onClose();
    } catch (err) {
      setError(err instanceof Error ? err.message : "Failed to hand off thread");
    }
  };

  return (
    <ModalShell title="Tab Hand Off" maxWidth="470px" onClose={onClose}>
      <form onSubmit={(e) => void handleConfirm(e)} className="flex flex-col gap-3">
        {!wb.hasExtensions && (
          <div
            className="rounded-[8px] px-3 py-2 text-[12px] leading-relaxed"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border-strong)",
              color: "var(--harn-fg-2)",
            }}
          >
            Tab Hand Off requires Gate 3b daemon extensions and is not yet available in Gate 1{" "}
            <code className="harn-mono">harnd</code>.
          </div>
        )}

        <div className="text-[13px]" style={{ color: "var(--harn-fg-2)" }}>
          Exports a read-only transcript snapshot to{" "}
          <code className="harn-mono">~/.harn/snapshots/</code> with authoritative Git diff facts
          and opens a clean target session.
        </div>

        <div
          className="rounded-[8px] px-3 py-2 text-[12px] leading-relaxed"
          style={{
            background: "var(--harn-decision-bg)",
            border: "1px solid var(--harn-decision-bd)",
            color: "var(--harn-decision-fg)",
          }}
        >
          <strong>Permission safety reset:</strong> Source mode{" "}
          <code className="harn-mono">{srcThread.permission_mode ?? "default"}</code> never inherits silently.
          Target thread resets to <code className="harn-mono">{resetModeLabel}</code>.
        </div>

        <div>
          <label className="mb-1 block text-[12px]" style={{ color: "var(--harn-fg-2)" }}>
            Target agent driver &amp; account
          </label>
          <div className="flex flex-col gap-1">
            {availableProviders.map((inst) => {
              const selected = inst.id === targetProviderId;
              return (
                <button
                  key={inst.id}
                  type="button"
                  onClick={() => setTargetProviderId(inst.id)}
                  className="flex cursor-pointer items-center justify-between rounded-[7px] px-3 py-2 text-left text-[13px]"
                  style={{
                    background: selected ? "var(--harn-elevated-2)" : "var(--harn-elevated)",
                    border: `1px solid ${selected ? "var(--harn-fg)" : "var(--harn-border)"}`,
                  }}
                >
                  <span>{inst.settings.label}</span>
                  {selected && <Check size={13} />}
                </button>
              );
            })}
          </div>
        </div>

        <div>
          <label className="mb-1 block text-[12px]" style={{ color: "var(--harn-fg-2)" }}>
            Destination
          </label>
          <div
            role="tablist"
            className="inline-flex rounded-[7px] p-0.5"
            style={{ background: "var(--harn-elevated)" }}
          >
            <button
              type="button"
              role="tab"
              aria-selected={destination === "current_workspace_tab"}
              onClick={() => setDestination("current_workspace_tab")}
              className="cursor-pointer rounded-[5px] px-2.5 py-1 text-[12px] font-medium"
              style={{
                background:
                  destination === "current_workspace_tab" ? "var(--harn-canvas)" : "transparent",
                color:
                  destination === "current_workspace_tab" ? "var(--harn-fg)" : "var(--harn-fg-2)",
              }}
            >
              New tab in {srcWs?.name ?? "workspace"}
            </button>
            <button
              type="button"
              role="tab"
              aria-selected={destination === "new_child_worktree"}
              onClick={() => setDestination("new_child_worktree")}
              className="cursor-pointer rounded-[5px] px-2.5 py-1 text-[12px] font-medium"
              style={{
                background:
                  destination === "new_child_worktree" ? "var(--harn-canvas)" : "transparent",
                color:
                  destination === "new_child_worktree" ? "var(--harn-fg)" : "var(--harn-fg-2)",
              }}
            >
              New child worktree
            </button>
          </div>
        </div>

        {destination === "new_child_worktree" && (
          <div>
            <label className="mb-1 block text-[12px]" style={{ color: "var(--harn-fg-2)" }}>
              Child branch name
            </label>
            <input
              type="text"
              value={childBranch}
              onChange={(e) => setChildBranch(e.target.value)}
              className="harn-mono h-8 w-full rounded-[7px] px-2.5 text-[13px] outline-none"
              style={{
                background: "var(--harn-elevated)",
                border: "1px solid var(--harn-border-strong)",
                color: "var(--harn-fg)",
              }}
            />
          </div>
        )}

        <div>
          <label className="mb-1 block text-[12px]" style={{ color: "var(--harn-fg-2)" }}>
            Next instruction (optional)
          </label>
          <textarea
            rows={2}
            value={instruction}
            onChange={(e) => setInstruction(e.target.value)}
            placeholder="Leave empty to use default deterministic continuation prompt..."
            className="w-full resize-none rounded-[7px] px-2.5 py-2 text-[13px] outline-none"
            style={{
              background: "var(--harn-elevated)",
              border: "1px solid var(--harn-border-strong)",
              color: "var(--harn-fg)",
            }}
          />
        </div>

        {error && (
          <div className="text-[12px]" style={{ color: "var(--harn-error-fg)" }}>
            {error}
          </div>
        )}

        <div className="flex justify-end gap-2 pt-1">
          <button
            type="button"
            onClick={onClose}
            className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] hover:bg-[var(--harn-hover)]"
            style={{ border: "1px solid var(--harn-border-strong)", color: "var(--harn-fg)" }}
          >
            Cancel
          </button>
          <button
            type="submit"
            disabled={!wb.hasExtensions}
            className="h-[30px] cursor-pointer rounded-[7px] px-3 text-[13px] font-medium disabled:cursor-not-allowed disabled:opacity-45"
            style={{ background: "var(--harn-ink-bg)", color: "var(--harn-ink-fg)" }}
          >
            Create Hand Off tab
          </button>
        </div>
      </form>
    </ModalShell>
  );
}
