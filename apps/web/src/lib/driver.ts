import type { DriverKind } from "@/generated/protocol";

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
