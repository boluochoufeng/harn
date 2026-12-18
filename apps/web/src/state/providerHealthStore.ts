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
  getTransport: () => RpcTransport;
  notify: (message: string) => void;
  onStateChange: () => void;
}

export class ProviderHealthStore {
  private providerHealthById: Record<ProviderInstanceId, ProviderInstanceHealth> = {};
  private healthProbeSeq = 0;
  private lastHealthUpdateSeqById: Record<ProviderInstanceId, number> = {};
  private readonly modelProbes = new WeakMap<ModelInfo, Promise<void>>();

  constructor(private readonly host: ProviderHealthHost) {}

  getHealthById(): Record<ProviderInstanceId, ProviderInstanceHealth> {
    return this.providerHealthById;
  }

  reset(): void {
    this.lastHealthUpdateSeqById = {};
    if (Object.keys(this.providerHealthById).length === 0) return;
    this.providerHealthById = {};
    this.host.onStateChange();
  }

  pruneToIds(survivingIds: ReadonlySet<ProviderInstanceId>): void {
    this.applyHealthInstances([], this.healthProbeSeq, { pruneToIds: survivingIds });
  }

  /** Drops removed accounts and fences out older in-flight probes for those IDs. */
  removeInstances(removedIds: ReadonlySet<ProviderInstanceId>): void {
    if (removedIds.size === 0) return;
    const seq = ++this.healthProbeSeq;
    let changed = false;
    let next = this.providerHealthById;
    for (const id of removedIds) {
      this.lastHealthUpdateSeqById[id] = seq;
      if (id in next) {
        if (next === this.providerHealthById) next = { ...next };
        delete next[id];
        changed = true;
      }
    }
    if (changed) {
      this.providerHealthById = next;
      this.host.onStateChange();
    }
  }

  probeOnBoot(
    bootProviders: readonly ProviderInstance[],
    sessionTransport: RpcTransport,
    isStillActive: () => boolean,
  ): void {
    if (bootProviders.length === 0) {
      this.reset();
      return;
    }
    const bootIds = new Set(bootProviders.map((inst) => inst.id));
    const probeSeq = ++this.healthProbeSeq;
    // Prune entries for removed providers immediately, then probe each account
    // independently so a slow or offline provider never stalls fast healthy accounts.
    this.applyHealthInstances([], probeSeq, { pruneToIds: bootIds });
    for (const inst of bootProviders) {
      void sessionTransport
        .call(METHOD_PROVIDER_PROBE_HEALTH, {
          instance_id: inst.id,
          freshness: "cached_or_probe",
        })
        .then((healthRes) => {
          if (!isStillActive()) return;
          this.applyHealthInstances(healthRes.instances, probeSeq);
        })
        .catch(() => {
          // Non-fatal background health probe failure; users can retry in Providers settings.
        });
    }
  }

  async probeAfterAddInstance(instance: ProviderInstance, callTransport: RpcTransport): Promise<void> {
    try {
      const probeSeq = ++this.healthProbeSeq;
      const healthRes = await callTransport.call(METHOD_PROVIDER_PROBE_HEALTH, {
        instance_id: instance.id,
        freshness: "force_refresh",
      });
      if (this.host.getTransport() === callTransport) {
        this.applyHealthInstances(healthRes.instances, probeSeq);
      }
    } catch (err) {
      this.host.notify(
        err instanceof Error
          ? `Added ${instance.label}, but follow-up probe failed: ${err.message}`
          : `Added ${instance.label}, but follow-up probe failed`,
      );
      return;
    }
    this.host.notify(`Added account ${instance.label}`);
  }

  readonly probeProviderHealth = async (
    instanceId?: ProviderInstanceId,
  ): Promise<ProviderInstanceHealth[]> => {
    const callTransport = this.host.getTransport();
    try {
      const probeSeq = ++this.healthProbeSeq;
      const healthRes = await callTransport.call(METHOD_PROVIDER_PROBE_HEALTH, {
        instance_id: instanceId ?? null,
        freshness: "force_refresh",
      });
      if (this.host.getTransport() !== callTransport) return [];
      this.applyHealthInstances(healthRes.instances, probeSeq);
      this.host.notify("Provider health refreshed");
      return healthRes.instances;
    } catch (err) {
      this.host.notify(err instanceof Error ? err.message : "Failed to probe provider health");
      return [];
    }
  };

  readonly probeModel = (
    instanceId: ProviderInstanceId,
    model: ModelInfo,
    opts?: { freshness?: ProbeFreshness },
  ): Promise<void> => {
    const freshness: ProbeFreshness = opts?.freshness ?? "cached_or_probe";
    const pending = this.modelProbes.get(model);
    if (pending && freshness !== "force_refresh") return pending;
    const callTransport = this.host.getTransport();
    const probe = (async () => {
      const { instances } = await callTransport.call(METHOD_PROVIDER_PROBE_HEALTH, {
        instance_id: instanceId,
        model_id: model.id,
        freshness,
      });
      const health = instances[0]?.health;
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
      if (this.modelProbes.get(model) === probe) {
        this.modelProbes.delete(model);
      }
    });
    this.modelProbes.set(model, probe);
    return probe;
  };

  private applyHealthInstances(
    instances: readonly ProviderInstanceHealth[],
    probeSeq: number,
    opts?: { pruneToIds?: ReadonlySet<ProviderInstanceId> },
  ): void {
    const seqById = this.lastHealthUpdateSeqById;
    const accepted: ProviderInstanceHealth[] = [];
    for (const h of instances) {
      if ((seqById[h.instance_id] ?? 0) > probeSeq) continue;
      seqById[h.instance_id] = probeSeq;
      accepted.push(h);
    }
    const next: Record<ProviderInstanceId, ProviderInstanceHealth> = {
      ...this.providerHealthById,
    };
    let changed = accepted.length > 0;
    if (opts?.pruneToIds) {
      for (const id of Object.keys(next)) {
        if (!opts.pruneToIds.has(id) && (seqById[id] ?? 0) <= probeSeq) {
          delete next[id];
          delete seqById[id];
          changed = true;
        }
      }
    }
    for (const h of accepted) {
      next[h.instance_id] = h;
    }
    if (changed) {
      this.providerHealthById = next;
      this.host.onStateChange();
    }
  }
}
