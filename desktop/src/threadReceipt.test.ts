import { afterEach, describe, expect, it, vi } from "vitest";
import { appendDaemonThreadMessage, type DaemonThreadRecord } from "./daemonApi";
import { ROUTE_HARNESS_PROMPT, ROUTE_THREADS } from "./browserDaemonTransport";
import { DEFAULT_DAEMON_DEPS, INITIAL_DAEMON_WORKSPACE, sendPromptToDaemonThread } from "./prompterShell";
import { applyHistoryAppend, applyHistoryPage } from "./workspaceSnapshots";

const tauri = vi.hoisted(() => ({ invoke: vi.fn(), isTauri: vi.fn() }));
vi.mock("@tauri-apps/api/core", () => tauri);

const stamp = "2026-12-19T00:00:00Z";
const older = { id: "old", role: "user", content: "prior", created_at: stamp } as const;
const thread: DaemonThreadRecord = {
  id: "chat", title: "Test", provider: "codex", model: "test", created_at: stamp, updated_at: stamp,
  messages: [older], pinned: true, message_count: 123,
};
const user = { ...older, id: "q", content: "question" };
const assistant = { ...older, id: "a", role: "assistant", content: "answer",
  partial: true, finish_reason: "length", metadata: { rag_trace: { hits: 1 } } } as const;
const receipt = { thread_id: thread.id, updated_at: "2026-12-19T00:00:01Z", message_count: 124 };
const request = { text: user.content, clarify: false, delegate: { mode: "off", streams: "auto" } } as const;

afterEach(() => {
  vi.resetAllMocks();
  vi.unstubAllGlobals();
});

describe.each(["native", "browser"])("%s explicit provider receipts", transport => {
  function mockTransport(...responses: unknown[]) {
    tauri.isTauri.mockReturnValue(transport === "native");
    vi.stubGlobal("window", { location: { protocol: "https:" } });
    const fetchMock = vi.fn<typeof fetch>();
    vi.stubGlobal("fetch", fetchMock);
    for (const response of responses) {
      if (transport === "native") tauri.invoke.mockResolvedValueOnce(response);
      else fetchMock.mockResolvedValueOnce(Response.json({ schema_version: 1, ...response as object }));
    }
    return () => transport === "native"
      ? tauri.invoke.mock.calls.map(([cmd, args]) => [cmd, args.payload])
      : fetchMock.mock.calls.map(([url, init]) => [url, JSON.parse(String(init?.body))]);
  }

  it("submits only the new messages and merges both commits into the loaded page", async () => {
    const calls = mockTransport(
      { message: user, receipt },
      { request_id: "req", content: "answer", finish_reason: "length", rag_trace: { hits: 1 } },
      { message: assistant, receipt: { ...receipt, message_count: 125 } },
    );
    const updates: DaemonThreadRecord[] = [];
    const result = await sendPromptToDaemonThread({
      thread, request, onThreadUpdated: row => updates.push(row),
    }, { ...DEFAULT_DAEMON_DEPS, providerDefaults: async () => ({}) });
    const append = transport === "native" ? "daemon_append_thread_message" : `${ROUTE_THREADS}/chat/messages`;
    const prompt = transport === "native" ? "daemon_harness_prompt" : ROUTE_HARNESS_PROMPT;
    expect(calls()).toEqual([
      [append, { role: "user", content: "question", response_view: "receipt" }],
      [prompt, expect.objectContaining({ thread_id: thread.id, prompt: "question" })],
      [append, { role: "assistant", content: "answer", partial: true, finish_reason: "length",
        metadata: assistant.metadata, response_view: "receipt" }],
    ]);
    expect(thread.messages).toEqual([older]);
    expect(updates[0].messages).toEqual([older, user]);
    expect(result.thread).toEqual({ ...thread, messages: [older, user, assistant],
      updated_at: receipt.updated_at, message_count: 125 });
    const loaded = applyHistoryPage({
      workspace: { ...INITIAL_DAEMON_WORKSPACE, selectedThreadId: thread.id }, pages: {}, recent: [],
    }, { thread, older_cursor: "abcd", has_more: true });
    const saved = updates.reduce(applyHistoryAppend, loaded);
    expect(saved.pages.chat).toMatchObject({ cursor: "abcd", hasMore: true });
    expect(saved.workspace.threads.chat.messages).toEqual([older, user, assistant]);
  });

  it("replaces an already seen id in place and keeps distinct ids with equal text", async () => {
    const current = { ...thread, messages: [{ ...user, content: "pending" }, { ...older, content: user.content }] };
    mockTransport({ message: user, receipt });
    const result = await appendDaemonThreadMessage(thread.id, {
      id: user.id, content: user.content, role: user.role,
    }, current);
    expect(result.thread.messages).toEqual([user, current.messages[1]]);
    expect(current.messages[0].content).toBe("pending");
  });

  it("rejects mismatched acknowledgements without retrying a possibly committed POST", async () => {
    const calls = mockTransport({ message: user, receipt: { ...receipt, thread_id: "wrong" } });
    await expect(appendDaemonThreadMessage(thread.id, { role: user.role, content: user.content }, thread))
      .rejects.toMatchObject({ code: "malformed_response", next_action: "verify_outcome" });
    expect(calls()).toHaveLength(1);
  });
});
