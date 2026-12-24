import { describe, expect, it, vi } from "vitest";
import {
  METHOD_PROVIDER_PROBE_HEALTH,
  type ModelInfo,
  type ProviderInstanceHealth,
  type ProviderInstance,
} from "@/generated/protocol";
import type { RpcTransport } from "@/rpc";
import { ProviderHealthStore } from "@/state/providerHealthStore";

const model: ModelInfo = {
  id: "carbon",
  display_name: "Carbon",
  is_default: true,
  reasoning_efforts: { state: "requires_model_probe" },
};

function account(id: string, selected: ModelInfo = model): ProviderInstanceHealth {
  return {
    instance_id: id,
    health: {
      state: "healthy",
      auth: { state: "authenticated", auth_mode: "oauth" },
      models: [selected],
      allowed_permission_modes: [],
    },
  };
}

function setup(ids = ["a"]) {
  const providers: ProviderInstance[] = ids.map((id) => ({
    id, driver_kind: "agy", revision: 1, isolation: { mode: "host_default" },
    settings: { label: id, worker_access: "enabled" }, created_at_ms: 1, updated_at_ms: 1,
  }));
  const call = vi.fn<RpcTransport["call"]>();
  const transport: RpcTransport = {
    mode: "mock",
    call,
    onNotification: vi.fn(),
    close: vi.fn(),
  };
  const onStateChange = vi.fn();
  const store = new ProviderHealthStore({ getProviders: () => providers, getTransport: () => transport, notify: vi.fn(), onStateChange });
  return { store, call, onStateChange, providers };
}

function deferredProbe() {
  let resolve!: (value: ProviderInstanceHealth) => void;
  const promise = new Promise<ProviderInstanceHealth>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

describe("ProviderHealthStore", () => {
  it("rejects older results only for accounts already refreshed by a newer probe", async () => {
    const { store, call } = setup(["a", "b"]);
    const slow = deferredProbe();
    const newer = account("a", { ...model, display_name: "Newer" });
    call.mockReturnValueOnce(slow.promise).mockResolvedValueOnce(account("b")).mockResolvedValueOnce(newer);
    const all = store.probeProviderHealth();
    await store.probeProviderHealth("a");
    slow.resolve(account("a"));
    await all;
    expect(store.getHealthById()).toEqual({ a: newer, b: account("b") });
  });

  it("prunes removed accounts and retains snapshot identity when nothing changes", async () => {
    const { store, call, onStateChange, providers } = setup(["a", "b"]);
    call.mockResolvedValueOnce(account("a")).mockResolvedValueOnce(account("b"));
    await store.probeProviderHealth();
    store.syncCatalog(providers.slice(1));
    const remaining = store.getHealthById();
    expect(remaining).toEqual({ b: account("b") });
    store.syncCatalog(providers.slice(1));
    expect(store.getHealthById()).toBe(remaining);
    expect(onStateChange).toHaveBeenCalledTimes(3);
  });

  it("shares pending model probes unless a forced refresh is requested", async () => {
    const { store, call } = setup();
    const slow = deferredProbe();
    const refreshed = { ...model, display_name: "Refreshed", is_default: false };
    call.mockResolvedValueOnce(account("a"))
      .mockReturnValueOnce(slow.promise)
      .mockResolvedValueOnce(account("a", refreshed));
    await store.probeProviderHealth();
    const pending = store.probeModel("a", model);
    expect(store.probeModel("a", model)).toBe(pending);
    const forced = store.probeModel("a", model, { freshness: "force_refresh" });
    expect(forced).not.toBe(pending);
    expect(call).toHaveBeenCalledTimes(3);
    expect(call).toHaveBeenLastCalledWith(METHOD_PROVIDER_PROBE_HEALTH, {
      instance_id: "a",
      model_id: model.id,
      freshness: "force_refresh",
    });
    await forced;
    slow.resolve(account("a"));
    await pending;
    expect(store.getHealthById().a).toEqual(account("a", { ...refreshed, is_default: true }));
  });

  it("ignores a late model probe after a full refresh replaces the same model ID", async () => {
    const { store, call } = setup();
    const slow = deferredProbe();
    const replacement = account("a", { ...model });
    call.mockResolvedValueOnce(account("a"))
      .mockReturnValueOnce(slow.promise)
      .mockResolvedValueOnce(replacement);
    await store.probeProviderHealth();
    const pending = store.probeModel("a", model);
    await store.probeProviderHealth();
    slow.resolve(account("a", { ...model, display_name: "Stale" }));
    await pending;
    expect(store.getHealthById().a).toBe(replacement);
  });

  it("discards probes from an earlier account revision", async () => {
    const { store, call, providers } = setup();
    const slow = deferredProbe();
    call.mockReturnValueOnce(slow.promise);
    const pending = store.probeProviderHealth();
    providers[0]!.revision++;
    store.syncCatalog(providers);
    slow.resolve(account("a"));
    await pending;
    expect(store.getHealthById()).toEqual({});
  });

  it("removeInstances clears entries and blocks older in-flight probes from resurrecting them", async () => {
    const { store, call } = setup();
    const slow = deferredProbe();
    call.mockReturnValueOnce(slow.promise);
    const pending = store.probeProviderHealth("a");
    store.removeInstances(new Set(["a"]));
    slow.resolve(account("a"));
    await pending;
    expect(store.getHealthById()).toEqual({});
  });
});
