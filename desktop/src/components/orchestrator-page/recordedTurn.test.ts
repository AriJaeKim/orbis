import { expect, it, vi } from "vitest";
import type { DaemonClientDeps } from "../../prompterShell";
import { sendRecordedTurn } from "./recordedTurn";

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
