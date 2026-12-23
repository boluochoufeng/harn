import { describe, expect, it, vi } from "vitest";
import {
  METHOD_THREAD_CANCEL_TURN, METHOD_THREAD_CREATE, METHOD_THREAD_QUEUE,
  METHOD_THREAD_RECONCILE_REQUEST, METHOD_THREAD_SEND_MESSAGE,
  RPC_CODE_INVALID_STATE_TRANSITION,
} from "@/generated/protocol";
import { MockTransport, type RpcMethodMap, type RpcMethodName } from "@/rpc";
import { ThreadStreamStore, type ThreadStreamHost } from "@/state/threadStreamStore";

function harness(transport: MockTransport) {
  const host: ThreadStreamHost = {
    getTransport: () => transport,
    getActiveWorkspaceId: () => "ws_feat_auth",
    getActiveThreadId: () => null,
    isComposingNewThread: () => true,
    setComposingNewThread: vi.fn(),
    findThread: () => undefined,
    hasWorkspace: () => true,
    hasThread: () => true,
    selectThread: vi.fn(),
    getQueueRevision: () => 0,
    updateQueue: vi.fn().mockResolvedValue(false),
    batch: (fn) => fn(),
    notify: vi.fn(),
    onStateChange: vi.fn(),
  };
  return { host, store: new ThreadStreamStore(host) };
}

describe("composer request identities", () => {
  it("rejects equal text from a different client before the matching event", async () => {
    const transport = new MockTransport();
    const { store } = harness(transport);
    let release!: () => void;
    const gate = new Promise<void>((resolve) => { release = resolve; });
    const spy = vi.spyOn(transport, "call").mockImplementationOnce(async () => {
      await gate;
      return { turn_id: "mine", event_seq: 3 };
    });
    const pending = store.sendMessage("t", "same");
    const localId = store.getState().pendingSendsByThreadId.t!.localId;
    expect(spy).toHaveBeenCalledWith(METHOD_THREAD_SEND_MESSAGE,
      expect.objectContaining({ client_request_id: localId }));
    const event = {
      kind: "user_message" as const, workspace_id: "ws_feat_auth", thread_id: "t",
      created_at_ms: 1, turn_id: "other",
    };
    store.ingestNotificationEvent({ ...event, seq: 1, payload: { text: "same", client_request_id: "other" } });
    store.ingestNotificationEvent({ ...event, seq: 2, payload: { text: "same" } });
    expect(store.getState().pendingSendsByThreadId.t?.localId).toBe(localId);
    store.ingestNotificationEvent({ ...event, seq: 3, turn_id: "mine", payload: { text: "same", client_request_id: localId } });
    expect(store.getState().pendingSendsByThreadId.t).toBeUndefined();
    release();
    expect(await pending).toBe(true);
    transport.close();
  });

  it("recovers a lost creation acknowledgement into an editable first prompt without sending", async () => {
    class LostResponse extends MockTransport {
      created = "";
      override async call<M extends RpcMethodName>(method: M, params: RpcMethodMap[M]["params"]) {
        const result = await super.call(method, params);
        if (method === METHOD_THREAD_CREATE) {
          this.created = (result as RpcMethodMap[typeof METHOD_THREAD_CREATE]["result"]).thread.id;
          throw new Error("Lost response");
        }
        return result;
      }
    }
    const transport = new LostResponse();
    const spy = vi.spyOn(transport, "call");
    const { host, store } = harness(transport);
    expect(await store.startThreadAndSend({
      workspaceId: "ws_feat_auth", providerInstanceId: "prov_agy", text: "first",
    })).toBe(false);
    expect(host.selectThread).toHaveBeenCalledWith("ws_feat_auth", transport.created);
    expect(store.getState().draftsByKey[`thread:${transport.created}`]?.text).toBe("first");
    expect(spy.mock.calls.map(([method]) => method)).toEqual([METHOD_THREAD_CREATE, METHOD_THREAD_RECONCILE_REQUEST]);
    transport.close();
  });

  it("seals unseen writes and checks cancellation before pausing a queued successor", async () => {
    const transport = new MockTransport();
    try {
      const thread_id = "thr_billing_oom";
      const target = { kind: "send_message" as const, thread_id };
      const client_request_id = crypto.randomUUID();
      expect(await transport.call(METHOD_THREAD_RECONCILE_REQUEST, { client_request_id, target }))
        .toEqual({ state: "not_committed" });
      await expect(transport.call(METHOD_THREAD_SEND_MESSAGE, { thread_id, text: "late", client_request_id }))
        .rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });
      const { turn_id } = await transport.call(METHOD_THREAD_SEND_MESSAGE, { thread_id, text: "run" });
      const queued = await transport.call(METHOD_THREAD_QUEUE, {
        thread_id, revision: 0, action: { kind: "enqueue", turn_id, client_request_id: "next", message: { text: "next" } },
      });
      await expect(transport.call(METHOD_THREAD_CANCEL_TURN, { thread_id, target: { kind: "turn", turn_id: "old" } }))
        .rejects.toMatchObject({ code: RPC_CODE_INVALID_STATE_TRANSITION });
      expect(await transport.call(METHOD_THREAD_QUEUE, { thread_id, revision: 0, action: { kind: "get" } }))
        .toEqual(queued);
      expect(await transport.call(METHOD_THREAD_RECONCILE_REQUEST, {
        client_request_id: "next", target: { kind: "enqueue", thread_id, turn_id },
      })).toEqual({ state: "enqueued", revision: queued.revision });
    } finally {
      transport.close();
    }
  });
});
