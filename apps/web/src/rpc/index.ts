import { MockTransport, type MockTransportOptions } from "./mockTransport";
import type { RpcTransport } from "./types";
import { resolveWebSocketUrl, WebSocketRpcTransport } from "./wsTransport";

export * from "./eventPayloads";
export * from "./mockTransport";
export * from "./types";
export * from "./wsTransport";

export type TransportSelection = { kind: "mock" } | { kind: "websocket"; url: string };

/**
 * Selects the runtime RPC transport. Defaults to live `harnd` over same-origin `/ws`
 * (forwarded by Vite dev proxy), while supporting `?transport=mock` for offline UI preview
 * and `?ws=<url>` / `VITE_HARN_WS_URL` overrides.
 */
export function resolveTransportSelection(
  search?: string,
  envWsUrl?: string,
): TransportSelection {
  const query = search ?? (typeof window !== "undefined" ? window.location.search : "");
  const params = new URLSearchParams(query);
  const modeParam = params.get("transport")?.trim().toLowerCase();
  const wsParam = params.get("ws")?.trim();
  const trimmedEnv = envWsUrl?.trim();

  if (modeParam === "mock") {
    return { kind: "mock" };
  }
  if (wsParam && wsParam.length > 0) {
    return { kind: "websocket", url: resolveWebSocketUrl(wsParam) };
  }
  if (modeParam === "ws" || modeParam === "websocket" || modeParam === "live") {
    const target =
      trimmedEnv && trimmedEnv.length > 0 && trimmedEnv.toLowerCase() !== "mock"
        ? trimmedEnv
        : "/ws";
    return { kind: "websocket", url: resolveWebSocketUrl(target) };
  }
  if (trimmedEnv && trimmedEnv.length > 0) {
    if (trimmedEnv.toLowerCase() === "mock") {
      return { kind: "mock" };
    }
    return { kind: "websocket", url: resolveWebSocketUrl(trimmedEnv) };
  }
  return { kind: "websocket", url: resolveWebSocketUrl("/ws") };
}

export function createRpcTransport(options?: MockTransportOptions): RpcTransport {
  const envWsUrl = import.meta.env.VITE_HARN_WS_URL as string | undefined;
  const selection = resolveTransportSelection(undefined, envWsUrl);
  if (selection.kind === "mock") {
    return new MockTransport(options);
  }
  return new WebSocketRpcTransport(selection.url);
}
