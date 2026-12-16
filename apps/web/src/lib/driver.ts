import type { DriverKind, QuotaAvailability } from "@/generated/protocol";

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

const WORKER_PROTECTION: Record<DriverKind, string> = {
  codex: "Sandboxed read-only (prompts on escalation)",
  qwen: "Blocks writes & shell (subject to saved Qwen rules)",
  agy: "Prompts before edits & commands",
  cursor: "Advisory read-only (no runtime shell block)",
};

export function driverWorkerProtectionNote(kind: DriverKind): string {
  return WORKER_PROTECTION[kind];
}
