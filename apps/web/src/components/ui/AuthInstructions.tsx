import { HarnRpcError } from "@/rpc";
import type { AuthGuidance, RpcErrorObject } from "@/generated/protocol";
import { useState } from "react";

export function authGuidanceFromError(error: RpcErrorObject | null) {
  const kind = error && new HarnRpcError(error).structuredKind;
  return kind?.kind === "authentication_required" ? kind.guidance : null;
}

export function AuthInstructions({ guidance, label }: { guidance: AuthGuidance; label?: string }) {
  const [status, setStatus] = useState("Copy");
  const action = guidance.action;
  return (
    <div className="flex flex-col gap-2 text-[12px]">
      <div>{guidance.instructions}</div>
      {action.kind !== "follow_provider_instructions" && (
        <>
          <span>{action.kind === "open_cli" ? "Open the CLI and sign in" : "Run this command in Terminal"}</span>
          <div className="flex items-center gap-2">
            <code className="min-w-0 flex-1 break-all rounded bg-[var(--harn-canvas)] p-2 text-[var(--harn-fg)]">{action.command}</code>
            <button type="button" className="cursor-pointer font-medium" aria-label={label ? `Copy login command for ${label}` : "Copy login command"}
              onClick={async () => {
                try {
                  await navigator.clipboard.writeText(action.command);
                  setStatus("Copied");
                } catch {
                  setStatus("Copy failed");
                }
              }}>{status}</button>
          </div>
        </>
      )}
    </div>
  );
}
