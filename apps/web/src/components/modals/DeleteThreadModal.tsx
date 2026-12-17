import { useEffect, useRef, useState } from "react";
import { RPC_CODE_NOT_FOUND, type ThreadId } from "@/generated/protocol";
import { HarnRpcError } from "@/rpc/types";
import { useWorkbench } from "@/state/workbenchStore";
import { ModalShell } from "./ModalShell";

export function DeleteThreadModal({ threadId, onClose }: { threadId: ThreadId; onClose: () => void }) {
  const wb = useWorkbench();
  const thread = wb.threads.find((t) => t.id === threadId);
  const { blocker, detachedChildCount, undeliveredWorkerCount } = wb.getThreadDeleteState(threadId);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const cancelRef = useRef<HTMLButtonElement>(null);
  const submitRef = useRef<HTMLButtonElement>(null);
  const disabled = busy || blocker !== null;

  useEffect(() => { cancelRef.current?.focus(); }, []);
  useEffect(() => {
    if (disabled && (document.activeElement === submitRef.current || document.activeElement === document.body)) {
      cancelRef.current?.focus();
    }
  }, [disabled]);

  if (!thread) return null;
  const hasNestedWorkers = thread.role.kind === "user" && wb.threads.some((t) =>
    t.parent_thread_id === threadId && t.role.kind === "worker" && t.workspace_id === thread.workspace_id,
  );

  async function submit() {
    if (busy || wb.getThreadDeleteState(threadId).blocker) return;
    setBusy(true);
    setError(null);
    try {
      await wb.deleteThread(threadId);
      onClose();
    } catch (err) {
      if (err instanceof HarnRpcError && err.code === RPC_CODE_NOT_FOUND) onClose();
      else setError(err instanceof Error ? err.message : "Failed to delete thread.");
    } finally {
      setBusy(false);
    }
  }

  return (
    <ModalShell title="Delete thread" onClose={onClose}>
      <p className="break-words text-[13px]">Permanently delete “{thread.title}”? This cannot be undone.</p>
      <section className="rounded-[8px] bg-[var(--harn-elevated)] p-3 text-[13px]">
        <h3 className="mb-1 font-semibold">Will be permanently deleted</h3>
        Messages, event history, queue records and worker batches dispatched by this thread.
      </section>
      <section className="rounded-[8px] bg-[var(--harn-elevated)] p-3 text-[13px]">
        <h3 className="mb-1 font-semibold">Will be kept</h3>
        Workspace files, Git branches and diff annotations. Links back to this thread will be cleared.
        {detachedChildCount > 0 && (
          <p className="mt-1">
            {detachedChildCount} child {detachedChildCount === 1 ? "thread" : "threads"} will be kept and detached.
            {hasNestedWorkers && " Nested workers will become top-level tabs."}
          </p>
        )}
      </section>
      {undeliveredWorkerCount > 0 && (
        <p className="rounded-[8px] border border-[var(--harn-decision-bd)] bg-[var(--harn-decision-bg)] p-3 text-[13px] text-[var(--harn-decision-fg)]">
          Deleting this thread will discard {undeliveredWorkerCount} undelivered worker {undeliveredWorkerCount === 1 ? "result" : "results"}.
        </p>
      )}
      {blocker && !busy && <p className="text-[13px]">{blocker}</p>}
      {error && <p role="alert" className="text-[13px] text-[var(--harn-error-fg)]">{error}</p>}
      <div className="flex justify-end gap-2 text-[13px]">
        <button ref={cancelRef} type="button" onClick={onClose}
          className="cursor-pointer rounded-[7px] border border-[var(--harn-border)] px-3 py-1.5 hover:bg-[var(--harn-hover)]">
          Cancel
        </button>
        <button ref={submitRef} type="button" disabled={disabled} onClick={submit}
          className="cursor-pointer rounded-[7px] px-3 py-1.5 text-white disabled:cursor-default disabled:opacity-50"
          style={{ background: "var(--harn-error)" }}>
          {busy ? "Deleting..." : "Delete thread"}
        </button>
      </div>
    </ModalShell>
  );
}
