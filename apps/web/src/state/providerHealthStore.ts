import {
  METHOD_PROVIDER_PROBE_HEALTH,
  type ModelInfo,
  type ProbeFreshness,
  type ProviderInstance,
  type ProviderInstanceHealth,
  type ProviderInstanceId,
} from "@/generated/protocol";
import type { RpcTransport } from "@/rpc";

export interface ProviderHealthHost {
  getProviders: () => readonly ProviderInstance[];
  getTransport: () => RpcTransport;
  notify: (message: string) => void;
  onStateChange: () => void;
}

export class ProviderHealthStore {
  private providerHealthById: Record<ProviderInstanceId, ProviderInstanceHealth> = {};
  private seq = 0;
  private readonly revisions = new Map<string, number>();
  private readonly tickets = new Map<string, number>();
  private readonly models = new Map<string, Promise<void>>();

  constructor(private readonly host: ProviderHealthHost) {}

  getHealthById() {
    return this.providerHealthById;
  }

  reset(): void {
    this.revisions.clear();
    this.tickets.clear();
    this.models.clear();
    this.providerHealthById = {};
    this.host.onStateChange();
  }

  syncCatalog(accounts: readonly ProviderInstance[]): ProviderInstance[] {
    const revisions = new Map(accounts.map((p) => [p.id, p.revision]));
    const changed = accounts.filter((p) => this.revisions.get(p.id) !== p.revision);
    const invalid = new Set<ProviderInstanceId>();
    for (const [id, revision] of this.revisions) {
      if (revision !== revisions.get(id)) invalid.add(id);
    }
    this.removeInstances(invalid);
    for (const p of changed) this.revisions.set(p.id, p.revision);
    return changed;
  }

  removeInstances(ids: ReadonlySet<string>): void {
    if (!ids.size) return;
    const next = { ...this.providerHealthById };
    for (const id of ids) {
      this.revisions.delete(id);
      this.tickets.delete(id);
      delete next[id];
    }
    this.providerHealthById = next;
    this.host.onStateChange();
  }

  private async probe(p: ProviderInstance, freshness: ProbeFreshness, transport: RpcTransport, active = () => true) {
    const ticket = ++this.seq;
    this.tickets.set(p.id, ticket);
    this.revisions.set(p.id, p.revision);
    const result = await transport.call(METHOD_PROVIDER_PROBE_HEALTH, { instance_id: p.id, freshness });
    if (
      !active() ||
      this.host.getTransport() !== transport ||
      this.tickets.get(p.id) !== ticket ||
      this.revisions.get(p.id) !== p.revision ||
      result.instance_id !== p.id
    ) return;
    this.providerHealthById = { ...this.providerHealthById, [p.id]: result };
    this.host.onStateChange();
    return result;
  }

  probeInBackground(accounts: readonly ProviderInstance[], transport: RpcTransport, active: () => boolean): void {
    for (const p of accounts) {
      void this.probe(p, "cached_or_probe", transport, active).catch((err) => {
        if (active()) this.host.notify(String(err));
      });
    }
  }

  readonly probeProviderHealth = async (instanceId?: ProviderInstanceId): Promise<ProviderInstanceHealth[]> => {
    const accounts = this.host.getProviders().filter((p) => !instanceId || p.id === instanceId);
    const results = await Promise.allSettled(accounts.map((p) => this.probe(p, "force_refresh", this.host.getTransport())));
    const failure = results.find((r) => r.status === "rejected");
    this.host.notify(failure ? String(failure.reason) : "Provider health refreshed");
    return results.flatMap((r) => r.status === "fulfilled" && r.value ? [r.value] : []);
  };

  readonly probeModel = (
    instanceId: ProviderInstanceId,
    model: ModelInfo,
    opts?: { freshness?: ProbeFreshness },
  ): Promise<void> => {
    const freshness: ProbeFreshness = opts?.freshness ?? "cached_or_probe";
    const revision = this.revisions.get(instanceId);
    const ticket = this.tickets.get(instanceId);
    const key = JSON.stringify([instanceId, revision, model.id, ticket]);
    const pending = this.models.get(key);
    if (pending && freshness !== "force_refresh") return pending;
    const callTransport = this.host.getTransport();
    let probe!: Promise<void>;
    probe = (async () => {
      const response = await callTransport.call(METHOD_PROVIDER_PROBE_HEALTH, {
        instance_id: instanceId,
        model_id: model.id,
        freshness,
      });
      if (this.models.get(key) !== probe || this.tickets.get(instanceId) !== ticket ||
          this.revisions.get(instanceId) !== revision || response.instance_id !== instanceId) return;
      const health = response.health;
      if (health?.state === "unavailable") throw new Error(health.error.message);
      const selected = health?.models.find((entry) => entry.id === model.id);
      if (!selected) throw new Error("Provider did not return the selected model");
      if (this.host.getTransport() !== callTransport) return;
      // Keep other models and the original default. A full refresh supersedes in-flight probes.
      const entry = this.providerHealthById[instanceId];
      if (entry?.health.state !== "healthy" || !entry.health.models.includes(model)) return;
      const models = entry.health.models.map((item) =>
        item === model ? { ...selected, is_default: item.is_default } : item,
      );
      this.providerHealthById = {
        ...this.providerHealthById,
        [instanceId]: { ...entry, health: { ...entry.health, models } },
      };
      this.host.onStateChange();
    })().finally(() => {
      if (this.models.get(key) === probe) {
        this.models.delete(key);
      }
    });
    this.models.set(key, probe);
    return probe;
  };

}
