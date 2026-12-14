import type { ApprovalOptionKind } from "@/generated/protocol";

export function isDenial(kind: ApprovalOptionKind): boolean {
  return kind === "deny_once" || kind === "deny_always" || kind === "cancel_turn";
}
