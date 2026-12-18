import type { DriverKind, QuotaAvailability, WorkerProtectionNotes } from "@/generated/protocol";

const DRIVER_NAMES: Record<DriverKind, string> = {
  codex: "Codex",
  agy: "Antigravity",
  qwen: "Qwen Code",
  cursor: "Cursor Agent",
};

export function driverDisplayName(kind: DriverKind): string {
  return DRIVER_NAMES[kind];
}

export function usesXdgIsolation(kind: DriverKind): boolean {
  return kind !== "codex";
}

export function usesSessionScopedEffort(kind: DriverKind): boolean {
  return kind !== "codex";
}

export function isQuotaAvailabilityRateLimited(
  availability: QuotaAvailability | undefined,
  nowMs = Date.now(),
): boolean {
  if (availability?.state !== "rate_limited") return false;
  return availability.earliest_reset_at_ms == null || nowMs < availability.earliest_reset_at_ms;
}

const WORKER_PROTECTION: Record<DriverKind, WorkerProtectionNotes> = {
  codex: {
    read_only: "Sandboxed read-only (prompts on escalation)",
    read_write: "Workspace-write sandbox (auto-review on escalation)",
  },
  qwen: {
    read_only: "Blocks writes & shell (subject to saved Qwen rules)",
    read_write: "Default edit mode (auto / acceptEdits / default by advertised support; no OS sandbox)",
  },
  agy: {
    read_only: "Prompts before edits & commands",
    read_write: "Default edit mode (auto / accept-edits / default by advertised support; no OS sandbox)",
  },
  cursor: {
    read_only: "Advisory read-only (no runtime shell block)",
    read_write: "Agent mode (no OS/shell sandbox from worktree)",
  },
};

export function driverWorkerProtectionNotes(kind: DriverKind): WorkerProtectionNotes {
  return WORKER_PROTECTION[kind];
}
