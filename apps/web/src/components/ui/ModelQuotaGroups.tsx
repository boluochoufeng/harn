import type { ModelQuotaGroup } from "@/generated/protocol";

export function ModelQuotaGroups({ groups }: { groups?: ModelQuotaGroup[] }) {
  return groups?.map((group) => (
    <div key={group.name} className="flex flex-col gap-1.5 text-[11.5px]">
      <div className="font-semibold" style={{ color: "var(--harn-fg)" }}>{group.name}</div>
      {group.pools.map((pool) => {
        const bp = pool.remaining_basis_points;
        return (
          <div key={pool.id} className="flex flex-col gap-0.5">
            <div className="flex items-baseline justify-between gap-2">
              <span style={{ color: "var(--harn-fg-2)" }}>{pool.name}</span>
              <span className="harn-mono shrink-0" style={{ color: bp === 0 ? "var(--harn-error)" : "var(--harn-fg)" }}>
                {bp == null ? "Unknown" : bp === 0 ? "Exhausted" : `${bp / 100}%`}
              </span>
            </div>
            {pool.resets_at_ms != null && (
              <span className="text-[11px]" style={{ color: "var(--harn-fg-muted)" }}>
                Resets {new Date(pool.resets_at_ms).toLocaleString()}
              </span>
            )}
          </div>
        );
      })}
    </div>
  ));
}
