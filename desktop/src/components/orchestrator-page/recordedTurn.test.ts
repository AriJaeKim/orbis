import { expect, it, vi } from "vitest";
import type { DaemonClientDeps } from "../../prompterShell";
import { pendingReceipt, refreshRecordedTurn, sendRecordedTurn } from "./recordedTurn";

it("announces the actual stable client ID once immediately before each POST, including retry", async () => {
  const thread = { id: "a", title: "Main", provider: "auto", model: "auto",
    created_at: "", updated_at: "", messages: [] };
  const events: string[] = [];
  const deps: DaemonClientDeps = {
    listDelegates: vi.fn(), createThread: vi.fn(), getThread: vi.fn().mockResolvedValue(thread),
    appendMessage: vi.fn(), getDelegate: vi.fn(), cancelDelegate: vi.fn(), createDelegate: vi.fn(),
    harnessPrompt: vi.fn(),
    webPrompt: async body => {
      events.push("post " + body.client_request_id);
      if (events.length === 2) throw new Error("unconfirmed");
      return { ok: true };
    },
  };
  const request = { text: "hello", clarify: false, delegate: { mode: "off", streams: "auto" },
    onRequestId: (id: string) => events.push("id " + id) } as const;
  await expect(sendRecordedTurn(thread, request, deps, [])).rejects.toThrow("unconfirmed");
  await sendRecordedTurn(thread, request, deps, []);
  const id = events[0].slice(3);
  expect(id).toBeTruthy();
  expect(events).toEqual(["id " + id, "post " + id, "id " + id, "post " + id]);
});

it("accepts a duplicate receipt only for the original append and keeps unrelated conflicts recoverable", async () => {
  const thread = { id: "replay", title: "Main", provider: "auto", model: "auto",
    created_at: "", updated_at: "", messages: [] };
  const webPrompt = vi.fn().mockResolvedValue({ ok: true, replayed: true, run_id: "worker", reply: "Run worker" });
  const getThread = vi.fn().mockResolvedValue(thread);
  const appendMessage = vi.fn().mockRejectedValueOnce(new Error("lost response"))
    .mockRejectedValueOnce({ status: 409, code: "AlreadyExists", message_id: "another" })
    .mockRejectedValueOnce({ http_status: 409, daemon_code: "harness_busy" });
  const deps: DaemonClientDeps = {
    listDelegates: vi.fn(), createThread: vi.fn(), getThread, appendMessage, getDelegate: vi.fn(),
    cancelDelegate: vi.fn(), createDelegate: vi.fn(), harnessPrompt: vi.fn(), webPrompt,
  };
  const sent = await sendRecordedTurn(thread, { text: "start", clarify: false,
    delegate: { mode: "smart", streams: "auto" } }, deps, []);
  const id = sent.receipt.clientRequestId;
  getThread.mockRejectedValueOnce({ http_status: 409, daemon_code: "conflict" });
  appendMessage.mockRejectedValueOnce({ code: "AlreadyExists", message_id: id });
  for (let i = 0; i < 3; ++i) {
    expect((await refreshRecordedTurn(thread, id, deps)).refreshNeeded).toBe(true);
    expect(pendingReceipt(thread.id)).toBe(id);
  }
  expect((await refreshRecordedTurn(thread, id, deps)).refreshNeeded).toBeUndefined();
  expect(pendingReceipt(thread.id)).toBeUndefined();
  expect(appendMessage.mock.calls.map(([, payload]) => payload.id)).toEqual([id, id, id, id]);
  expect(webPrompt).toHaveBeenCalledOnce();
});
