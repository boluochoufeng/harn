import {
  JSONRPC_VERSION,
  NOTIF_CATALOG_CHANGED,
  NOTIF_CATALOG_SNAPSHOT,
  NOTIF_EVENT_APPENDED,
  NOTIF_FOCUS_COUNTS_CHANGED,
  NOTIF_PROJECTION_SNAPSHOT_END,
  NOTIF_WORKER_BATCH_CHANGED,
  NOTIF_QUOTA_UPDATED,
  NOTIF_THREAD_MODEL_CHANGED,
  NOTIF_THREAD_QUEUE_CHANGED,
  NOTIF_THREAD_STATUS_CHANGED,
  NOTIF_THREAD_STREAM_DELTA,
  NOTIF_THREAD_STREAM_SNAPSHOT,
  RPC_CODE_INTERNAL_ERROR,
  type CatalogChangedNotification,
  type CatalogSnapshotNotification,
  type EventAppendedNotification,
  type FocusCountsChangedNotification,
  type JsonValue,
  type QuotaUpdatedNotification,
  type RpcFrame,
  type RpcRequest,
  type ThreadModelChangedNotification,
  type WorkerBatchChangedNotification,
  type ProjectionSnapshotEndNotification,
  type ThreadQueueChangedNotification,
  type ThreadStatusChangedNotification,
  type ThreadStreamDeltaNotification,
  type ThreadStreamSnapshotNotification,
} from "@/generated/protocol";
import {
  HarnRpcError,
  type RpcMethodMap,
  type RpcMethodName,
  type RpcNotificationEvent,
  type RpcTransport,
} from "./types";

interface PendingCall {
  resolve: (value: JsonValue) => void;
  reject: (reason: unknown) => void;
}

/**
 * Resolves a configured WebSocket target (`ws://...`, `wss://...`, or same-origin path like `/ws`)
 * into a concrete WebSocket URL using `window.location` when running in a browser.
 */
export function resolveWebSocketUrl(rawUrl: string, loc?: Pick<Location, "protocol" | "host">): string {
  const trimmed = rawUrl.trim();
  if (/^wss?:\/\//i.test(trimmed)) {
    return trimmed;
  }
  const normalizedPath = trimmed.startsWith("/") ? trimmed : `/${trimmed}`;
  const locationObj = loc ?? (typeof window !== "undefined" ? window.location : undefined);
  if (locationObj?.host) {
    const scheme = locationObj.protocol === "https:" ? "wss:" : "ws:";
    return `${scheme}//${locationObj.host}${normalizedPath}`;
  }
  return `ws://127.0.0.1:5173${normalizedPath}`;
}

/**
 * JSON-RPC 2.0 WebSocket transport for connecting `apps/web` to `harnd`'s loopback WebSocket bridge
 * (directly or via Vite's `/ws` proxy) speaking exact Gate 1 `harn-protocol` frames.
 */
export class WebSocketRpcTransport implements RpcTransport {
  readonly mode = "websocket" as const;
  readonly endpoint: string;

  private socket: WebSocket | null = null;
  private readyPromise: Promise<void> | null = null;
  private rejectReady: ((reason: unknown) => void) | null = null;
  private readonly pending = new Map<number, PendingCall>();
  private readonly listeners = new Set<(event: RpcNotificationEvent) => void>();
  private readonly closeListeners = new Set<(reason: string) => void>();
  private nextId = 1;
  private closed = false;
  private intentionalClose = false;

  constructor(url: string) {
    this.endpoint = resolveWebSocketUrl(url);
  }

  private ensureConnected(): Promise<void> {
    if (this.closed) {
      return Promise.reject(
        new HarnRpcError({
          code: RPC_CODE_INTERNAL_ERROR,
          message: `harnd WebSocket connection is closed (${this.endpoint})`,
        }),
      );
    }
    if (this.readyPromise) {
      return this.readyPromise;
    }

    this.readyPromise = new Promise<void>((resolve, reject) => {
      let settled = false;
      const finishResolve = () => {
        if (settled) return;
        settled = true;
        this.rejectReady = null;
        resolve();
      };
      const finishReject = (reason: unknown) => {
        if (settled) return;
        settled = true;
        this.rejectReady = null;
        reject(reason);
      };
      this.rejectReady = finishReject;

      let socket: WebSocket;
      try {
        socket = new WebSocket(this.endpoint);
      } catch (err) {
        this.closed = true;
        finishReject(
          new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message:
              err instanceof Error
                ? `Invalid harnd WebSocket URL (${this.endpoint}): ${err.message}`
                : `Invalid harnd WebSocket URL (${this.endpoint})`,
          }),
        );
        return;
      }

      this.socket = socket;

      socket.addEventListener("open", () => {
        finishResolve();
      });

      socket.addEventListener("error", () => {
        finishReject(
          new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message: `Cannot connect to harnd WebSocket bridge at ${this.endpoint}`,
          }),
        );
      });

      socket.addEventListener("message", (evt) => {
        if (typeof evt.data !== "string") return;
        this.handleFrame(evt.data);
      });

      socket.addEventListener("close", (evt) => {
        this.closed = true;
        const reasonText =
          evt.reason && evt.reason.trim().length > 0
            ? evt.reason.trim()
            : evt.code && evt.code !== 1000
              ? `WebSocket closed (code ${evt.code})`
              : "Connection to harnd closed";
        const err = new HarnRpcError({
          code: RPC_CODE_INTERNAL_ERROR,
          message: reasonText,
        });
        finishReject(
          new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message: `Cannot connect to harnd at ${this.endpoint} (${reasonText})`,
          }),
        );
        for (const entry of this.pending.values()) {
          entry.reject(err);
        }
        this.pending.clear();
        if (!this.intentionalClose) {
          for (const listener of this.closeListeners) {
            listener(reasonText);
          }
        }
      });
    });

    return this.readyPromise;
  }

  async call<M extends RpcMethodName>(
    method: M,
    params: RpcMethodMap[M]["params"],
  ): Promise<RpcMethodMap[M]["result"]> {
    await this.ensureConnected();
    if (this.closed || !this.socket || this.socket.readyState !== WebSocket.OPEN) {
      throw new HarnRpcError({
        code: RPC_CODE_INTERNAL_ERROR,
        message: `harnd WebSocket connection is closed (${this.endpoint})`,
      });
    }
    const id = this.nextId++;
    const frame: RpcRequest = {
      jsonrpc: JSONRPC_VERSION,
      id,
      method,
      params: params as unknown as Record<string, JsonValue>,
    };
    const socket = this.socket;
    return new Promise<RpcMethodMap[M]["result"]>((resolve, reject) => {
      this.pending.set(id, {
        resolve: (value) => resolve(value as unknown as RpcMethodMap[M]["result"]),
        reject,
      });
      try {
        socket.send(JSON.stringify(frame));
      } catch (sendErr) {
        this.pending.delete(id);
        reject(
          new HarnRpcError({
            code: RPC_CODE_INTERNAL_ERROR,
            message:
              sendErr instanceof Error
                ? `Failed to send RPC frame: ${sendErr.message}`
                : "Failed to send RPC frame",
          }),
        );
      }
    });
  }

  onNotification(listener: (event: RpcNotificationEvent) => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  onClose(listener: (reason: string) => void): () => void {
    this.closeListeners.add(listener);
    return () => {
      this.closeListeners.delete(listener);
    };
  }

  close(): void {
    this.intentionalClose = true;
    this.closed = true;
    const err = new HarnRpcError({
      code: RPC_CODE_INTERNAL_ERROR,
      message: "RPC transport closed",
    });
    this.rejectReady?.(err);
    for (const entry of this.pending.values()) {
      entry.reject(err);
    }
    this.pending.clear();
    if (
      this.socket &&
      (this.socket.readyState === WebSocket.OPEN ||
        this.socket.readyState === WebSocket.CONNECTING)
    ) {
      this.socket.close();
    }
  }

  private handleFrame(raw: string): void {
    let parsed: RpcFrame;
    try {
      parsed = JSON.parse(raw) as RpcFrame;
    } catch {
      return;
    }

    if ("id" in parsed && parsed.id !== undefined && parsed.id !== null) {
      const id = typeof parsed.id === "number" ? parsed.id : Number(parsed.id);
      const pending = this.pending.get(id);
      if (!pending) return;
      this.pending.delete(id);
      if ("error" in parsed && parsed.error) {
        pending.reject(new HarnRpcError(parsed.error));
      } else if ("result" in parsed && parsed.result !== undefined) {
        pending.resolve(parsed.result);
      }
      return;
    }

    if ("method" in parsed && typeof parsed.method === "string") {
      this.dispatchNotification(parsed.method, parsed.params);
    }
  }

  private dispatchNotification(method: string, params: unknown): void {
    let event: RpcNotificationEvent | null = null;
    if (method === NOTIF_CATALOG_SNAPSHOT) {
      event = { method, params: params as CatalogSnapshotNotification };
    } else if (method === NOTIF_CATALOG_CHANGED) {
      event = { method, params: params as CatalogChangedNotification };
    } else if (method === NOTIF_EVENT_APPENDED) {
      event = { method, params: params as EventAppendedNotification };
    } else if (method === NOTIF_THREAD_MODEL_CHANGED) {
      event = { method, params: params as ThreadModelChangedNotification };
    } else if (method === NOTIF_WORKER_BATCH_CHANGED) {
      event = { method, params: params as WorkerBatchChangedNotification };
    } else if (method === NOTIF_PROJECTION_SNAPSHOT_END) {
      event = { method, params: params as ProjectionSnapshotEndNotification };
    } else if (method === NOTIF_THREAD_QUEUE_CHANGED) {
      event = { method, params: params as ThreadQueueChangedNotification };
    } else if (method === NOTIF_THREAD_STREAM_DELTA) {
      event = { method, params: params as ThreadStreamDeltaNotification };
    } else if (method === NOTIF_THREAD_STREAM_SNAPSHOT) {
      event = { method, params: params as ThreadStreamSnapshotNotification };
    } else if (method === NOTIF_THREAD_STATUS_CHANGED) {
      event = { method, params: params as ThreadStatusChangedNotification };
    } else if (method === NOTIF_FOCUS_COUNTS_CHANGED) {
      event = { method, params: params as FocusCountsChangedNotification };
    } else if (method === NOTIF_QUOTA_UPDATED) {
      event = { method, params: params as QuotaUpdatedNotification };
    }
    if (!event) return;
    for (const listener of this.listeners) {
      listener(event);
    }
  }
}
