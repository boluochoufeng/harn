import type {
  DriverKind,
  ProviderInstance,
  QuotaAvailability,
  WorkerProtectionNotes,
} from "@/generated/protocol";

/** Canonical display ordering shared by provider grouping and add-account presets. */
export const DRIVER_KINDS: readonly DriverKind[] = ["codex", "agy", "qwen", "cursor"];

const DRIVER_NAMES: Record<DriverKind, string> = {
  codex: "Codex",
  agy: "Antigravity",
  qwen: "Qwen Code",
  cursor: "Cursor Agent",
};

export function driverDisplayName(kind: DriverKind): string {
  return DRIVER_NAMES[kind];
}

/** Matches SQLite/Turso `COLLATE NOCASE` and daemon `eq_ignore_ascii_case` after trimming. */
export function normalizeProviderLabel(raw: string): string {
  return raw.trim().replace(/[A-Z]/g, (ch) => ch.toLowerCase());
}

/** Groups provider accounts by canonical driver order with host-default logins first. */
export function groupProvidersByDriver(
  instances: readonly ProviderInstance[],
): Array<{ driverKind: DriverKind; instances: ProviderInstance[] }> {
  const byDriver = new Map<DriverKind, ProviderInstance[]>();
  for (const inst of instances) {
    const bucket = byDriver.get(inst.driver_kind) ?? [];
    bucket.push(inst);
    byDriver.set(inst.driver_kind, bucket);
  }
  const groups: Array<{ driverKind: DriverKind; instances: ProviderInstance[] }> = [];
  for (const driverKind of DRIVER_KINDS) {
    const bucket = byDriver.get(driverKind);
    if (!bucket?.length) continue;
    bucket.sort((a, b) => Number(Boolean(a.isolated_home_dir)) - Number(Boolean(b.isolated_home_dir)));
    groups.push({ driverKind, instances: bucket });
  }
  return groups;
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
