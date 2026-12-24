import { DRIVER_DESCRIPTORS, type DriverKind, type ProviderInstance, type QuotaDisplayState } from "@/generated/protocol";

export const DRIVER_KINDS = DRIVER_DESCRIPTORS.map((driver) => driver.kind);

export function driverDescriptor(kind: DriverKind) {
  return DRIVER_DESCRIPTORS.find((driver) => driver.kind === kind)!;
}

export function driverDisplayName(kind: DriverKind): string {
  return driverDescriptor(kind).display_name;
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
    bucket.sort((a, b) => Number(a.isolation.mode === "managed") - Number(b.isolation.mode === "managed"));
    groups.push({ driverKind, instances: bucket });
  }
  return groups;
}

export function usesSessionScopedEffort(kind: DriverKind): boolean {
  return driverDescriptor(kind).effort_scope === "session";
}

export function isRateLimited(state: QuotaDisplayState | undefined): boolean {
  return state?.state === "rate_limited";
}

export function driverWorkerProtectionNotes(kind: DriverKind) {
  return driverDescriptor(kind).worker_protection;
}
