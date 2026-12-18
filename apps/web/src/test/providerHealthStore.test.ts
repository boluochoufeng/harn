import { describe, expect, it, vi } from "vitest";
import {
  METHOD_PROVIDER_PROBE_HEALTH,
  type ModelInfo,
  type ProviderInstanceHealth,
  type ProviderProbeHealthResult,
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
    label: id,
    driver_kind: "agy",
    health: {
      state: "healthy",
      auth: { state: "authenticated", auth_mode: "oauth" },
      quota_support: "none",
      models: [selected],
      allowed_permission_modes: [],
    },
  };
}

function setup() {
  const call = vi.fn<RpcTransport["call"]>();
  const transport: RpcTransport = {
    mode: "mock",
    call,
    onNotification: vi.fn(),
    close: vi.fn(),
  };
  const onStateChange = vi.fn();
  const store = new ProviderHealthStore({ getTransport: () => transport, notify: vi.fn(), onStateChange });
  return { store, call, onStateChange };
}

function deferredProbe() {
  let resolve!: (value: ProviderProbeHealthResult) => void;
  const promise = new Promise<ProviderProbeHealthResult>((done) => {
    resolve = done;
  });
  return { promise, resolve };
}

describe("ProviderHealthStore", () => {
  it("rejects older results only for accounts already refreshed by a newer probe", async () => {
    const { store, call } = setup();
    const slow = deferredProbe();
    const newer = { ...account("a"), label: "Newer" };
    call.mockReturnValueOnce(slow.promise).mockResolvedValueOnce({ instances: [newer] });
    const all = store.probeProviderHealth();
    await store.probeProviderHealth("a");
    slow.resolve({ instances: [account("a"), account("b")] });
    await all;
    expect(store.getHealthById()).toEqual({ a: newer, b: account("b") });
  });

  it("prunes removed accounts and retains snapshot identity when nothing changes", async () => {
    const { store, call, onStateChange } = setup();
    call.mockResolvedValueOnce({ instances: [account("a"), account("b")] });
    await store.probeProviderHealth();
    store.pruneToIds(new Set(["b"]));
    const remaining = store.getHealthById();
    expect(remaining).toEqual({ b: account("b") });
    store.pruneToIds(new Set(["b"]));
    expect(store.getHealthById()).toBe(remaining);
    expect(onStateChange).toHaveBeenCalledTimes(2);
  });

  it("shares pending model probes unless a forced refresh is requested", async () => {
    const { store, call } = setup();
    const slow = deferredProbe();
    const refreshed = { ...model, display_name: "Refreshed", is_default: false };
    call.mockResolvedValueOnce({ instances: [account("a")] })
      .mockReturnValueOnce(slow.promise)
      .mockResolvedValueOnce({ instances: [account("a", refreshed)] });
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
    slow.resolve({ instances: [account("a")] });
    await pending;
    expect(store.getHealthById().a).toEqual(account("a", { ...refreshed, is_default: true }));
  });

  it("ignores a late model probe after a full refresh replaces the same model ID", async () => {
    const { store, call } = setup();
    const slow = deferredProbe();
    const replacement = account("a", { ...model });
    call.mockResolvedValueOnce({ instances: [account("a")] })
      .mockReturnValueOnce(slow.promise)
      .mockResolvedValueOnce({ instances: [replacement] });
    await store.probeProviderHealth();
    const pending = store.probeModel("a", model);
    await store.probeProviderHealth();
    slow.resolve({ instances: [account("a", { ...model, display_name: "Stale" })] });
    await pending;
    expect(store.getHealthById().a).toBe(replacement);
  });

  it("removeInstances clears entries and blocks older in-flight probes from resurrecting them", async () => {
    const { store, call } = setup();
    const slow = deferredProbe();
    call.mockReturnValueOnce(slow.promise);
    const pending = store.probeProviderHealth("a");
    store.removeInstances(new Set(["a"]));
    slow.resolve({ instances: [account("a")] });
    await pending;
    expect(store.getHealthById()).toEqual({});
  });
});
