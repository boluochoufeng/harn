import { act, render, screen, waitFor } from "@testing-library/react";
import { describe, expect, it } from "vitest";
import {
  resolveDirectListenHost,
  StageConnectionBanners,
  StageOnboardingHero,
} from "@/components/stage/StageEmptyStates";
import {
  METHOD_SYSTEM_HELLO,
  METHOD_SYSTEM_STATUS,
  METHOD_SYSTEM_SUBSCRIBE_EVENTS,
  NOTIF_CATALOG_SNAPSHOT,
  NOTIF_FOCUS_COUNTS_CHANGED,
  NOTIF_PROJECTION_SNAPSHOT_END,
  type SystemHelloResult,
  type SystemStatusResult,
  type SystemSubscribeEventsResult,
} from "@/generated/protocol";
import {
  resolveTransportSelection,
  resolveWebSocketUrl,
  type RpcMethodMap,
  type RpcMethodName,
  type RpcNotificationEvent,
  type RpcTransport,
} from "@/rpc";
import { WorkbenchProvider } from "@/state/workbenchStore";
import { DaemonSettingsSection } from "@/components/modals/settings/GeneralAndDaemonSections";
import { testDaemon } from "./daemonFixture";

class StubEndpointTransport implements RpcTransport {
  readonly mode = "websocket" as const;
  readonly endpoint: string | undefined;
  private readonly failHello: boolean;
  private readonly listeners = new Set<(event: RpcNotificationEvent) => void>();
  private readonly closeListeners = new Set<(reason: string) => void>();

  constructor(opts: { endpoint?: string; failHello?: boolean }) {
    this.endpoint = opts.endpoint;
    this.failHello = opts.failHello ?? false;
  }

  async call<M extends RpcMethodName>(method: M): Promise<RpcMethodMap[M]["result"]> {
    if (method === METHOD_SYSTEM_HELLO) {
      if (this.failHello) {
        throw new Error(`Cannot connect to harnd at ${this.endpoint ?? "/ws"}`);
      }
      const result: SystemHelloResult = {
        daemon: testDaemon,
        latest_event_seq: 0,
      };
      return result as unknown as RpcMethodMap[M]["result"];
    }
    if (method === METHOD_SYSTEM_STATUS) {
      const result: SystemStatusResult = {
        focus_counts: { needs_decision: 0, ready: 0, error: 0 },
        active_turns: 0,
        memory_rss_bytes: null,
        cgroup_available: null,
      };
      return result as unknown as RpcMethodMap[M]["result"];
    }
    if (method === METHOD_SYSTEM_SUBSCRIBE_EVENTS) {
      const events: RpcNotificationEvent[] = [
        {
          method: NOTIF_CATALOG_SNAPSHOT,
          params: { projects: [], workspaces: [], threads: [], provider_instances: [] },
        },
        {
          method: NOTIF_FOCUS_COUNTS_CHANGED,
          params: { needs_decision: 0, error: 0, ready: 0 },
        },
        { method: NOTIF_PROJECTION_SNAPSHOT_END, params: {} },
      ];
      for (const event of events) {
        for (const listener of this.listeners) listener(event);
      }
      const result: SystemSubscribeEventsResult = { latest_event_seq: 0 };
      return result as unknown as RpcMethodMap[M]["result"];
    }
    throw new Error(`Unexpected RPC method in stub transport: ${method}`);
  }

  onNotification(listener: (event: RpcNotificationEvent) => void): () => void {
    this.listeners.add(listener);
    return () => this.listeners.delete(listener);
  }

  onClose(listener: (reason: string) => void): () => void {
    this.closeListeners.add(listener);
    return () => this.closeListeners.delete(listener);
  }

  disconnect(reason: string): void {
    for (const listener of this.closeListeners) listener(reason);
  }

  close(): void {}
}

it("distinguishes an unavailable RSS measurement from unsupported cgroups", async () => {
  render(
    <WorkbenchProvider transport={new StubEndpointTransport({})}>
      <DaemonSettingsSection />
    </WorkbenchProvider>,
  );
  expect(await screen.findByText("Unsupported")).toBeInTheDocument();
  expect(screen.getByText("Unavailable")).toBeInTheDocument();
  expect(screen.getByText("harnd 0.1.0")).toBeInTheDocument();
});

describe("StageEmptyStates connection retry hints", () => {
  it("extracts host:port only for explicit plain ws numeric loopback endpoints with nonzero port", () => {
    const viteLoc = { protocol: "http:", host: "127.0.0.1:5179" };
    const direct = resolveTransportSelection("?ws=ws://127.0.0.1:4879/ws");
    expect(direct.kind).toBe("websocket");
    if (direct.kind === "websocket") {
      expect(resolveDirectListenHost(direct.url, viteLoc)).toBe("127.0.0.1:4879");
    }

    const fromEnv = resolveTransportSelection("", "ws://[::1]:4888/ws");
    expect(fromEnv.kind).toBe("websocket");
    if (fromEnv.kind === "websocket") {
      expect(resolveDirectListenHost(fromEnv.url, viteLoc)).toBe("[::1]:4888");
    }

    // URL-normalized loopback variants (127/8 and ::1) remain accepted.
    expect(resolveDirectListenHost("ws://127.0.0.2:4879/ws", viteLoc)).toBe("127.0.0.2:4879");
    expect(resolveDirectListenHost("ws://127.1:4879/ws", viteLoc)).toBe("127.0.0.1:4879");
    expect(resolveDirectListenHost("ws://[0:0::1]:4879/ws", viteLoc)).toBe("[::1]:4879");

    // Same-origin /ws resolves to the Vite dev/proxy host (not HARN_WS_TARGET), so avoid guessing a port.
    expect(resolveDirectListenHost(resolveWebSocketUrl("/ws", viteLoc), viteLoc)).toBeNull();
    expect(
      resolveDirectListenHost(
        resolveWebSocketUrl("/ws", { protocol: "https:", host: "harn.local:8443" }),
        { host: "harn.local:8443" },
      ),
    ).toBeNull();
    expect(resolveDirectListenHost("ws://127.0.0.1:5179/custom", viteLoc)).toBeNull();
    expect(resolveDirectListenHost("ws://[::1]:5179/ws", { host: "[::1]:5179" })).toBeNull();

    // Reject shell-metacharacter hosts, DNS names, non-loopback IPs, IPv4-mapped IPv6, TLS, and port 0.
    for (const rejected of [
      "/ws",
      null,
      "not a url",
      "ws://dev;box:4879/ws",
      "ws://dev%3Bbox:4879/ws",
      "ws://dev$(id):4879/ws",
      "ws://dev`id`:4879/ws",
      "ws://dev&box:4879/ws",
      "ws://localhost:4879/ws",
      "ws://192.168.1.10:4879/ws",
      "ws://0.0.0.0:4879/ws",
      "ws://[::ffff:127.0.0.1]:4879/ws",
      "wss://127.0.0.1:4879/ws",
      "wss://harn.example.com/ws",
      "ws://127.0.0.1:0/ws",
      "ws://127.0.0.1/ws",
      "http://127.0.0.1:4879/ws",
    ]) {
      expect(resolveDirectListenHost(rejected, viteLoc), String(rejected)).toBeNull();
    }
  });

  it("shows the configured non-default host on initial failure and disconnect for direct endpoints", async () => {
    const failed = new StubEndpointTransport({
      endpoint: "ws://127.0.0.1:4879/ws",
      failHello: true,
    });
    const { unmount } = render(
      <WorkbenchProvider transport={failed}>
        <StageConnectionBanners />
        <StageOnboardingHero />
      </WorkbenchProvider>,
    );

    await waitFor(() => {
      expect(screen.getAllByText("harnd --ws-listen 127.0.0.1:4879")).toHaveLength(2);
    });
    expect(screen.queryByText(/127\.0\.0\.1:4869/)).not.toBeInTheDocument();
    unmount();

    const live = new StubEndpointTransport({ endpoint: "ws://[::1]:4879/ws" });
    render(
      <WorkbenchProvider transport={live}>
        <StageConnectionBanners />
        <StageOnboardingHero />
      </WorkbenchProvider>,
    );
    await waitFor(() => {
      expect(screen.getByText(/Connected to local harnd 0\.1\.0/)).toBeInTheDocument();
    });

    act(() => live.disconnect("WebSocket closed (code 1006)"));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("harnd --ws-listen '[::1]:4879'");
    expect(alert).not.toHaveTextContent("127.0.0.1:4869");
  });

  it("falls back to the generic hint for non-loopback or shell-separator ?ws= hosts", async () => {
    const unsafe = new StubEndpointTransport({
      endpoint: "ws://dev;box:4879/ws",
      failHello: true,
    });
    render(
      <WorkbenchProvider transport={unsafe}>
        <StageConnectionBanners />
        <StageOnboardingHero />
      </WorkbenchProvider>,
    );

    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Start or restart the configured harnd daemon and retry.");
    expect(screen.queryByText(/--ws-listen/)).not.toBeInTheDocument();
  });

  it("uses a generic restart hint for same-origin /ws proxy endpoints without hardcoding 4869 or the proxy port", async () => {
    const proxiedEndpoint = resolveWebSocketUrl("/ws");
    const failed = new StubEndpointTransport({ endpoint: proxiedEndpoint, failHello: true });
    const { unmount } = render(
      <WorkbenchProvider transport={failed}>
        <StageConnectionBanners />
        <StageOnboardingHero />
      </WorkbenchProvider>,
    );

    const alertOnBoot = await screen.findByRole("alert");
    const heroHeading = screen.getByRole("heading", { name: "Local harnd daemon is unreachable" });
    const hero = heroHeading.parentElement;
    expect(hero).not.toBeNull();
    expect(alertOnBoot).toHaveTextContent(
      "Start or restart the configured harnd daemon and retry.",
    );
    expect(hero).toHaveTextContent("Start or restart the configured harnd daemon and retry.");
    expect(screen.queryByText(/--ws-listen/)).not.toBeInTheDocument();
    expect(screen.queryByText(/127\.0\.0\.1:4869/)).not.toBeInTheDocument();
    unmount();

    const live = new StubEndpointTransport({ endpoint: proxiedEndpoint });
    render(
      <WorkbenchProvider transport={live}>
        <StageConnectionBanners />
        <StageOnboardingHero />
      </WorkbenchProvider>,
    );
    await waitFor(() => {
      expect(screen.getByText(/Connected to local harnd 0\.1\.0/)).toBeInTheDocument();
    });

    act(() => live.disconnect("Connection to harnd closed"));
    const alert = await screen.findByRole("alert");
    expect(alert).toHaveTextContent("Start or restart the configured harnd daemon and retry.");
    expect(alert).not.toHaveTextContent("127.0.0.1:4869");
    if (window.location.host) {
      expect(alert).not.toHaveTextContent(window.location.host);
    }
  });
});
