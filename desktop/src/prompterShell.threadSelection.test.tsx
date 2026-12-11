import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";
import { OrchestratorPageView } from "./components/orchestrator-page/OrchestratorPage";
import type { DaemonThreadRecord } from "./daemonApi";
import {
  applyPromptThreadUpdate,
  INITIAL_DAEMON_WORKSPACE,
  promptUpdateMaySelectThread,
  sendPromptToDaemonThread,
  threadMessagesToStreamEntries,
  type DaemonClientDeps,
  type DaemonWorkspaceState,
  type PromptThreadUpdateStage,
} from "./prompterShell";

function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => { resolve = res; });
  return { promise, resolve };
}

function thread(id: string, title = id): DaemonThreadRecord {
  return { id, title, provider: "claude", model: "test-model", created_at: "2026-12-07T00:00:00Z", updated_at: "2026-12-07T00:00:00Z", messages: [] };
}

function makeHarness(initial: DaemonWorkspaceState) {
  let state = initial;
  let navigationIntent = 0;
  let switches = 0;
  const select = (threadId: string) => {
    if (state.selectedThreadId !== threadId) switches += 1;
    navigationIntent += 1;
    state = { ...state, selectedThreadId: threadId };
  };
  const start = (source: DaemonThreadRecord | null, deps: DaemonClientDeps) => {
    const intentAtSend = navigationIntent;
    return sendPromptToDaemonThread({
      thread: source,
      request: { text: "question", clarify: false, delegate: { mode: "off", streams: 2 } },
      onThreadUpdated: (updated, stage: PromptThreadUpdateStage) => {
        const maySelect = promptUpdateMaySelectThread(stage, intentAtSend, navigationIntent);
        if (maySelect && state.selectedThreadId !== updated.id) switches += 1;
        state = applyPromptThreadUpdate(state, updated, maySelect);
      },
    }, deps);
  };
  return { get state() { return state; }, get switches() { return switches; }, select, start };
}

function depsFor(opts: {
  create?: () => Promise<DaemonThreadRecord>;
  reply: Promise<string>;
}): DaemonClientDeps {
  let messageId = 0;
  const threads = new Map<string, DaemonThreadRecord>();
  return {
    listThreads: async () => [], listDelegates: async () => [],
    createThread: async () => {
      const created = opts.create ? await opts.create() : thread("created");
      threads.set(created.id, created);
      return created;
    },
    getThread: async (id) => threads.get(id) ?? thread(id),
    appendMessage: async (id, message) => {
      const current = threads.get(id) ?? thread(id);
      const entry = { id: `message-${++messageId}`, role: message.role, content: message.content, created_at: "2026-12-07T00:00:00Z" };
      const updated = { ...current, messages: [...current.messages, entry] };
      threads.set(id, updated);
      return { thread: updated, message: entry };
    },
    createDelegate: async () => { throw new Error("unused"); },
    getDelegate: async () => { throw new Error("unused"); },
    cancelDelegate: async () => { throw new Error("unused"); },
    harnessPrompt: async () => ({
      request_id: "offline-test", target: "claude", model: "test-model", content: await opts.reply,
      finish_reason: null, usage: { prompt_tokens: null, completion_tokens: null, total_tokens: null }, elapsed_ms: 0,
    }),
  };
}

function visibleComposer(state: DaemonWorkspaceState) {
  const active = state.selectedThreadId ? state.threads[state.selectedThreadId] : null;
  return renderToStaticMarkup(<OrchestratorPageView
    layout="split" state={{ status: "idle", model: active?.model ?? "n/a" }}
    entries={threadMessagesToStreamEntries(active)} draft="draft for selected thread" clarify={false}
    delegateMode="off" delegateStreams={2} readOnly={false}
  />);
}

describe("thread-bound deferred prompt updates", () => {
  it("keeps B and its composer visible when A replies in the background", async () => {
    const reply = deferred<string>();
    const a = thread("A");
    const b = thread("B", "Thread B");
    const harness = makeHarness({ ...INITIAL_DAEMON_WORKSPACE, threads: { A: a, B: b }, selectedThreadId: "A" });
    const sending = harness.start(a, depsFor({ reply: reply.promise }));
    harness.select("B");
    reply.resolve("A reply");
    await sending;

    expect(harness.state.selectedThreadId).toBe("B");
    expect(harness.state.threads.A.messages.map((message) => message.content)).toEqual(["question", "A reply"]);
    expect(harness.switches).toBe(1);
    const composer = visibleComposer(harness.state);
    expect(composer).toContain('aria-label="Prompt"');
    expect(composer).toContain("draft for selected thread");
    expect(composer).not.toContain("A reply");
  });

  it("selects a newly created thread when creation finishes before navigation changes", async () => {
    const created = deferred<DaemonThreadRecord>();
    const reply = deferred<string>();
    const harness = makeHarness(INITIAL_DAEMON_WORKSPACE);
    const sending = harness.start(null, depsFor({ create: () => created.promise, reply: reply.promise }));
    created.resolve(thread("new-thread"));
    await Promise.resolve();
    await Promise.resolve();
    expect(harness.state.selectedThreadId).toBe("new-thread");
    reply.resolve("created reply");
    await sending;
    expect(harness.state.threads["new-thread"].messages.map((message) => message.content)).toEqual(["question", "created reply"]);
  });

  it("keeps B selected when first-thread creation is delayed across navigation", async () => {
    const created = deferred<DaemonThreadRecord>();
    const reply = deferred<string>();
    const b = thread("B", "Thread B");
    const harness = makeHarness({ ...INITIAL_DAEMON_WORKSPACE, threads: { B: b }, selectedThreadId: null });
    const sending = harness.start(null, depsFor({ create: () => created.promise, reply: reply.promise }));
    harness.select("B");
    created.resolve(thread("new-thread"));
    await Promise.resolve();
    await Promise.resolve();
    reply.resolve("created reply");
    await sending;

    expect(harness.state.selectedThreadId).toBe("B");
    expect(harness.state.threads["new-thread"].messages.map((message) => message.content)).toEqual(["question", "created reply"]);
    expect(harness.switches).toBe(1);
    expect(visibleComposer(harness.state)).toContain("draft for selected thread");
  });
});
