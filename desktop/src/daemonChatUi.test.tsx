// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const tauriMocks = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => true),
  invoke: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));

vi.mock("@tauri-apps/api/core", () => ({
  isTauri: tauriMocks.isTauri,
  invoke: tauriMocks.invoke,
}));

import { App, refreshLoadedThreadPage } from "./App";
import type {
  DaemonDelegateRun,
  DaemonLiveView,
  DaemonThreadRecord,
  HarnessPromptResponse,
  SsePollResult,
} from "./daemonApi";
import { DEMO_PROVIDERS_PACING } from "./demo";
import {
  INITIAL_DAEMON_WORKSPACE,
  applyDaemonLiveEvent,
  prompterStateFromThread,
  sendPromptToDaemonThread,
  threadMessagesToStreamEntries,
  type DaemonClientDeps,
  type DaemonWorkspaceState,
} from "./prompterShell";
import { ThreadsWorkspaceDrawer } from "./ThreadsWorkspace";
import type { ThreadSummaryView } from "./threadsWorkspaceModel";
import type { ProviderConfig } from "./types";

function makeLiveView(): DaemonLiveView {
  return {
    source: "live",
    fallback_reason: null,
    status: {
      pid: 4242,
      interval_s: 60,
      updated_at: new Date().toISOString(),
      snapshot_at: new Date().toISOString(),
      level: "OK",
      weekly_pct: 25,
      weekly_elapsed_pct: 30,
      session_pct: 15,
      meters: {},
    },
    pacing: null,
    providers: null,
    snapshot: null,
  };
}

function makeProviders(): ProviderConfig {
  return {
    config_found: true,
    meters: ["claude"],
    providers: [
      {
        id: "anthropic",
        name: "Anthropic",
        meter_source: "claude",
        metered: true,
        auth_mode: "subscription",
        key_env_names: [],
        burn_policy: "highest",
      },
    ],
  };
}

function makePacing() {
  return DEMO_PROVIDERS_PACING;
}

function makeThread(overrides: Partial<DaemonThreadRecord> = {}): DaemonThreadRecord {
  return {
    id: "thr-1",
    title: "Main Thread",
    provider: "claude",
    model: "claude-sonnet-4-6",
    created_at: "2026-12-07T18:00:00Z",
    updated_at: "2026-12-07T18:01:00Z",
    messages: [],
    ...overrides,
  };
}

describe("prompterShell daemon helpers", () => {
  it("merges an overlapping completion page into all 48 loaded messages without moving the older cursor", () => {
    const thread = makeThread({
      id: "thr-48",
      messages: Array.from({ length: 48 }, (_, index) => ({
        id: `m-${index + 1}`,
        role: index % 2 === 0 ? "user" : "assistant",
        content: `Loaded message ${index + 1}`,
        created_at: new Date(Date.UTC(2026, 11, 7, 0, index)).toISOString(),
      })),
    });
    const latestPage = makeThread({
      id: thread.id,
      messages: Array.from({ length: 16 }, (_, index) => {
        const number = index + 34;
        return { ...thread.messages[number - 1], content: number === 49 ? "New completion" : `Loaded message ${number}` };
      }).slice(0, 15).concat({
        id: "m-49", role: "assistant", content: "New completion", created_at: "2026-12-07T00:49:00.000Z",
      }),
    });
    const pageState = { cursor: "before-first-loaded-page", hasMore: true, loading: false };
    const visibleAnchor = threadMessagesToStreamEntries(thread).find((entry) => entry.text === "Loaded message 20");

    const result = refreshLoadedThreadPage(thread, pageState, {
      thread: latestPage,
      older_cursor: "newer-page-cursor",
      has_more: true,
    });

    expect(result.kind).toBe("merge");
    if (result.kind !== "merge") return;
    expect(result.thread.messages.map((message) => message.id)).toEqual([...thread.messages.map((message) => message.id), "m-49"]);
    expect(new Set(result.thread.messages.map((message) => message.id)).size).toBe(49);
    expect(result.thread.messages[result.thread.messages.length - 1]?.content).toBe("New completion");
    expect(result.thread.messages[19].id).toBe("m-20");
    expect(threadMessagesToStreamEntries(result.thread).find((entry) => entry.text === "Loaded message 20")).toEqual(visibleAnchor);
    expect(result.pageState).toEqual(pageState);
  });

  it("keeps the loaded window on a same-clear-boundary gap", () => {
    const thread = makeThread({
      id: "thr-gap",
      messages: Array.from({ length: 48 }, (_, index) => ({
        id: `m-${index + 1}`, role: "user", content: `Loaded message ${index + 1}`, created_at: "2026-12-07T00:00:00Z",
      })),
    });
    const result = refreshLoadedThreadPage(thread, { cursor: "before-loaded", hasMore: true, loading: false }, {
      thread: makeThread({
        id: thread.id,
        messages: Array.from({ length: 16 }, (_, index) => ({
          id: `gap-${index + 1}`, role: "assistant", content: `Gap message ${index + 1}`, created_at: "2026-12-07T01:00:00Z",
        })),
      }),
      older_cursor: null,
      has_more: false,
    });

    expect(result).toEqual({ kind: "gap" });
    expect(thread.messages).toHaveLength(48);
    expect(thread.messages[0].id).toBe("m-1");
    expect(thread.messages[47].id).toBe("m-48");
  });

  it("surfaces an explicit history refresh after a completion page has no overlap", async () => {
    localStorage.setItem("fw_desktop_onboarding_v1", JSON.stringify({ completed: true, skipped: false, mode: "vibe" }));
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockReset();
    const thread = makeThread({ id: "thr-gap-ui", title: "Gap UI Thread" });
    const loaded = Array.from({ length: 48 }, (_, index) => ({
      id: `m-${index + 1}`, role: "user" as const, content: `Loaded history ${index + 1}`, created_at: "2026-12-07T00:00:00Z",
    }));
    let latestRequests = 0;
    let resolvePoll!: (result: SsePollResult) => void;
    tauriMocks.invoke.mockImplementation(async (cmd) => {
      switch (cmd) {
        case "get_daemon_live_view": return makeLiveView();
        case "get_providers": return makeProviders();
        case "get_providers_pacing": return makePacing();
        case "daemon_list_threads": return [thread];
        case "daemon_list_delegates": return [];
        case "daemon_get_thread_page": {
          latestRequests += 1;
          return {
            thread: { ...thread, messages: latestRequests === 1 ? loaded.slice(32) : Array.from({ length: 16 }, (_, index) => ({
              id: `gap-${index + 1}`, role: "assistant" as const, content: `Gap page ${index + 1}`, created_at: "2026-12-07T01:00:00Z",
            })) },
            older_cursor: "older-1",
            has_more: true,
          };
        }
        case "daemon_poll_events": return await new Promise((resolve) => { resolvePoll = resolve; });
        default: return null;
      }
    });

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Threads/i }));
    fireEvent.click(await screen.findByText(thread.title));
    expect(await screen.findByText("Loaded history 48")).toBeTruthy();
    await waitFor(() => expect(resolvePoll).toBeTypeOf("function"));
    resolvePoll({ frames: [{ id: "evt-gap-ui", event: "message", data: JSON.stringify({ type: "thread_message_delta", thread_id: thread.id, message_id: "m-48", delta: "", done: true }) }], last_event_id: "evt-gap-ui", eof: false });
    expect(await screen.findByRole("button", { name: "Refresh thread history" })).toBeTruthy();
    expect(screen.getByText("Loaded history 33")).toBeTruthy();
    expect(screen.queryByText("Gap page 1")).toBeNull();
    expect(latestRequests).toBe(2);
  });

  it("discards loaded history after the latest clear event changes", () => {
    const priorClear = { cleared_at: "2026-12-07T00:00:00Z", cleared_count: 48, handoff_message_id: "clear-1" };
    const thread = makeThread({
      id: "thr-clear",
      clear_events: [priorClear],
      messages: Array.from({ length: 48 }, (_, index) => ({
        id: `m-${index + 1}`, role: "user", content: `Loaded message ${index + 1}`, created_at: "2026-12-07T00:00:00Z",
      })),
    });
    const fresh = makeThread({
      id: thread.id,
      clear_events: [priorClear, { cleared_at: "2026-12-07T02:00:00Z", cleared_count: 48, handoff_message_id: "clear-2" }],
      messages: [{ id: "handoff-2", role: "system", content: "History cleared", created_at: "2026-12-07T02:00:00Z" }],
    });
    const result = refreshLoadedThreadPage(thread, { cursor: "stale-cursor", hasMore: true, loading: false }, {
      thread: fresh,
      older_cursor: null,
      has_more: false,
    });

    expect(result.kind).toBe("clear");
    if (result.kind !== "clear") return;
    expect(result.thread.messages.map((message) => message.id)).toEqual(["handoff-2"]);
    expect(result.pageState).toEqual({ cursor: null, hasMore: false, loading: false });
  });

  it("sendPromptToDaemonThread creates a thread when none is selected, appends user + assistant messages", async () => {
    const created = makeThread({ id: "thr-new", title: "Hello daemon" });
    const afterUser = makeThread({
      id: "thr-new",
      title: "Hello daemon",
      messages: [{ id: "m-1", role: "user", content: "Hello daemon", created_at: "2026-12-07T18:02:00Z" }],
    });
    const afterAssistant = makeThread({
      id: "thr-new",
      title: "Hello daemon",
      messages: [
        { id: "m-1", role: "user", content: "Hello daemon", created_at: "2026-12-07T18:02:00Z" },
        { id: "m-2", role: "assistant", content: "Hi from fw-daemon", created_at: "2026-12-07T18:02:01Z" },
      ],
    });
    const reply: HarnessPromptResponse = {
      request_id: "req-1",
      target: "claude",
      model: "claude-sonnet-4-6",
      content: "Hi from fw-daemon",
      finish_reason: "stop",
      usage: { prompt_tokens: 10, completion_tokens: 5, total_tokens: 15 },
      elapsed_ms: 120,
    };

    const deps: DaemonClientDeps = {
      listThreads: vi.fn(),
      listDelegates: vi.fn(),
      createThread: vi.fn(async () => created),
      getThread: vi.fn(),
      appendMessage: vi
        .fn()
        .mockResolvedValueOnce({ message: afterUser.messages[0], thread: afterUser })
        .mockResolvedValueOnce({ message: afterAssistant.messages[1], thread: afterAssistant }),
      createDelegate: vi.fn(),
      getDelegate: vi.fn(),
      cancelDelegate: vi.fn(),
      harnessPrompt: vi.fn(async () => reply),
    };

    const updates: DaemonThreadRecord[] = [];
    const res = await sendPromptToDaemonThread(
      {
        thread: null,
        request: { text: "Hello daemon", clarify: false, delegate: { mode: "off", streams: 4 } },
        onThreadUpdated: (t) => updates.push(t),
      },
      deps,
    );

    expect(res.accepted).toBe(true);
    expect(res.thread.id).toBe("thr-new");
    expect(res.thread.messages).toHaveLength(2);
    expect(deps.createThread).toHaveBeenCalledTimes(1);
    expect(deps.harnessPrompt).toHaveBeenCalledWith({
      target: "claude",
      model: "claude-sonnet-4-6",
      prompt: "Hello daemon",
      thread_id: "thr-new",
    });
    expect(updates).toHaveLength(3);
  });

  it("sendPromptToDaemonThread passes thread_id when sending a follow-up prompt in an existing thread", async () => {
    const existing = makeThread({
      id: "thr-existing",
      messages: [
        { id: "m-1", role: "user", content: "First", created_at: "2026-12-07T18:00:00Z" },
        { id: "m-2", role: "assistant", content: "Reply 1", created_at: "2026-12-07T18:00:01Z" },
      ],
    });
    const afterUser = makeThread({
      id: "thr-existing",
      messages: [
        ...existing.messages,
        { id: "m-3", role: "user", content: "Follow up", created_at: "2026-12-07T18:01:00Z" },
      ],
    });
    const afterAssistant = makeThread({
      id: "thr-existing",
      messages: [
        ...afterUser.messages,
        { id: "m-4", role: "assistant", content: "Reply 2", created_at: "2026-12-07T18:01:01Z" },
      ],
    });
    const reply: HarnessPromptResponse = {
      request_id: "req-2",
      target: "claude",
      model: "claude-sonnet-4-6",
      content: "Reply 2",
      finish_reason: "stop",
      usage: { prompt_tokens: 20, completion_tokens: 6, total_tokens: 26 },
      elapsed_ms: 95,
    };
    const deps: DaemonClientDeps = {
      listThreads: vi.fn(),
      listDelegates: vi.fn(),
      createThread: vi.fn(),
      getThread: vi.fn(),
      appendMessage: vi
        .fn()
        .mockResolvedValueOnce({ message: afterUser.messages[2], thread: afterUser })
        .mockResolvedValueOnce({ message: afterAssistant.messages[3], thread: afterAssistant }),
      createDelegate: vi.fn(),
      getDelegate: vi.fn(),
      cancelDelegate: vi.fn(),
      harnessPrompt: vi.fn(async () => reply),
    };

    const res = await sendPromptToDaemonThread(
      {
        thread: existing,
        request: { text: "Follow up", clarify: false, delegate: { mode: "off", streams: 4 } },
      },
      deps,
    );

    expect(res.accepted).toBe(true);
    expect(deps.createThread).not.toHaveBeenCalled();
    expect(deps.harnessPrompt).toHaveBeenCalledWith({
      target: "claude",
      model: "claude-sonnet-4-6",
      prompt: "Follow up",
      thread_id: "thr-existing",
    });
  });

  it("applyDaemonLiveEvent tracks deltas, delegate state changes, prompt flight, and Last-Event-ID", () => {
    let state: DaemonWorkspaceState = {
      ...INITIAL_DAEMON_WORKSPACE,
      selectedThreadId: "thr-1",
      delegates: {
        "del-1": {
          id: "del-1",
          parent_thread_id: "thr-1",
          provider: "claude",
          model: "claude-sonnet-4-6",
          state: "starting",
          summary: null,
          updated_at: "2026-12-07T18:00:00Z",
        },
      },
    };
    state = applyDaemonLiveEvent(
      state,
      { type: "harness_prompt_started", request_id: "r1", target: "claude", model: "claude-sonnet-4-6" },
      "evt-1",
    );
    expect(state.promptInFlight).toBe(true);
    expect(state.lastEventId).toBe("evt-1");

    state = applyDaemonLiveEvent(
      state,
      { type: "thread_message_delta", thread_id: "thr-1", message_id: "m-stream", delta: "Hel" },
      "evt-2",
    );
    state = applyDaemonLiveEvent(
      state,
      { type: "thread_message_delta", thread_id: "thr-1", message_id: "m-stream", delta: "lo!" },
      "evt-3",
    );
    expect(state.streamingMessages["thr-1"]["m-stream"]).toBe("Hello!");

    // Unseen delegate without a known parent is not guessed into selectedThreadId.
    state = applyDaemonLiveEvent(
      state,
      { type: "delegate_state_changed", task_id: "del-unseen", state: "working", summary: "Unknown parent" },
      "evt-3b",
    );
    expect(state.delegates["del-unseen"]).toBeUndefined();

    state = applyDaemonLiveEvent(
      state,
      { type: "delegate_state_changed", task_id: "del-1", state: "working", summary: "Running checks" },
      "evt-4",
    );
    expect(state.delegates["del-1"].state).toBe("working");
    expect(state.delegates["del-1"].summary).toBe("Running checks");

    const entries = threadMessagesToStreamEntries(
      makeThread({ id: "thr-1" }),
      Object.values(state.delegates),
      state.streamingMessages["thr-1"],
    );
    expect(entries.map((e) => e.text)).toEqual(["Hello!", "Running checks"]);

    const orchState = prompterStateFromThread(null, true, makeThread({ model: "claude-opus-4-6" }), true);
    expect(orchState).toEqual({ status: "running", model: "claude-opus-4-6" });
  });
});

afterEach(() => {
  cleanup();
  localStorage.clear();
});

describe("ThreadsWorkspaceDrawer delegate controls", () => {
  it("invokes onLaunchDelegate and onCancelDelegate for active child delegates", () => {
    const onLaunchDelegate = vi.fn();
    const onCancelDelegate = vi.fn();
    const threads: ThreadSummaryView[] = [
      {
        id: "thr-1",
        title: "Root Thread",
        provider: "claude",
        model: "claude-sonnet-4-6",
        createdAtEpochS: 1_765_000_000,
        updatedAtEpochS: 1_765_000_010,
        messageCount: 1,
        runState: "idle",
        parentThreadId: null,
        unreadCount: 0,
      },
      {
        id: "del-1",
        title: "Audit repo",
        provider: "claude",
        model: "claude-sonnet-4-6",
        createdAtEpochS: 1_765_000_015,
        updatedAtEpochS: 1_765_000_020,
        messageCount: null,
        runState: "working",
        parentThreadId: "thr-1",
        unreadCount: 0,
      },
    ];

    render(
      <ThreadsWorkspaceDrawer
        threads={threads}
        selectedThreadId="thr-1"
        nowEpochS={1_765_000_030}
        onSelectThread={vi.fn()}
        onCreateThread={vi.fn()}
        delegateDraft="Run unit tests"
        onDelegateDraftChange={vi.fn()}
        onLaunchDelegate={onLaunchDelegate}
        onCancelDelegate={onCancelDelegate}
      />,
    );

    fireEvent.click(screen.getByRole("button", { name: "Delegate" }));
    expect(onLaunchDelegate).toHaveBeenCalledWith("thr-1", "Run unit tests");

    fireEvent.click(screen.getByRole("button", { name: "Cancel Audit repo" }));
    expect(onCancelDelegate).toHaveBeenCalledWith("del-1");
  });
});

describe("App live daemon threads, prompt, delegates, and SSE integration", () => {
  beforeEach(() => {
    localStorage.setItem(
      "fw_desktop_onboarding_v1",
      JSON.stringify({ completed: true, skipped: false, mode: "vibe" }),
    );
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockReset();
  });

  it("refreshes a healthy dashboard before expiry without restarting chat", async () => {
    vi.useFakeTimers();
    tauriMocks.invoke.mockImplementation(async (cmd) => {
      switch (cmd) {
        case "get_daemon_live_view": return makeLiveView();
        case "get_providers": return makeProviders();
        case "get_providers_pacing": return makePacing();
        case "daemon_list_threads":
        case "daemon_list_delegates": return [];
        case "daemon_poll_events": return new Promise(() => undefined);
        default: return null;
      }
    });
    const calls = (cmd: string) => tauriMocks.invoke.mock.calls.filter(([name]) => name === cmd).length;
    try {
      const view = render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(calls("daemon_poll_events")).toBe(1);
      for (let cycle = 1; cycle <= 3; cycle++) {
        await act(async () => { await vi.advanceTimersByTimeAsync(150_000); });
        expect(calls("get_daemon_live_view")).toBe(cycle + 1);
        expect(calls("daemon_poll_events")).toBe(1);
      }
      view.unmount();
      await vi.advanceTimersByTimeAsync(150_000);
      expect(calls("get_daemon_live_view")).toBe(4);
    } finally {
      vi.useRealTimers();
    }
  });

  it("loads threads, creates a thread, sends a prompt, renders reply, and updates via SSE", async () => {
    const initialThread = makeThread({
      id: "thr-1",
      title: "Existing Thread",
      messages: [{ id: "m-0", role: "user", content: "Initial question", created_at: "2026-12-07T18:00:00Z" }],
    });
    const createdThread = makeThread({ id: "thr-2", title: "New Thread" });
    const afterUser = makeThread({
      id: "thr-2",
      title: "New Thread",
      messages: [{ id: "m-1", role: "user", content: "Check status", created_at: "2026-12-07T18:02:00Z" }],
    });
    const afterAssistant = makeThread({
      id: "thr-2",
      title: "New Thread",
      messages: [
        { id: "m-1", role: "user", content: "Check status", created_at: "2026-12-07T18:02:00Z" },
        { id: "m-2", role: "assistant", content: "All systems green.", created_at: "2026-12-07T18:02:01Z" },
      ],
    });

    let pollCount = 0;
    tauriMocks.invoke.mockImplementation(async (cmd, args) => {
      switch (cmd) {
        case "get_daemon_live_view":
          return makeLiveView();
        case "get_providers":
          return makeProviders();
        case "get_providers_pacing":
          return makePacing();
        case "daemon_list_threads":
          return [initialThread];
        case "daemon_list_delegates":
          return [];
        case "daemon_create_thread":
          return createdThread;
        case "daemon_get_thread_page":
          return { thread: (args as { id: string }).id === "thr-1" ? initialThread : afterAssistant, older_cursor: null, has_more: false };
        case "daemon_append_thread_message": {
          const p = (args as { payload: { role: string } }).payload;
          return p.role === "user"
            ? { message: afterUser.messages[0], thread: afterUser }
            : { message: afterAssistant.messages[1], thread: afterAssistant };
        }
        case "daemon_get_toggles":
          return { toggles: { provider_granularity: {} } };
        case "daemon_harness_prompt":
          return {
            request_id: "req-1",
            target: "claude",
            model: "claude-sonnet-4-6",
            content: "All systems green.",
            finish_reason: "stop",
            usage: { prompt_tokens: 12, completion_tokens: 6, total_tokens: 18 },
            elapsed_ms: 42,
          };
        case "daemon_poll_events": {
          pollCount += 1;
          if (pollCount === 1) {
            const res: SsePollResult = {
              frames: [
                {
                  id: "evt-10",
                  event: "message",
                  data: JSON.stringify({
                    type: "thread_message_delta",
                    thread_id: "thr-1",
                    message_id: "m-sse",
                    delta: "Live SSE chunk",
                  }),
                },
              ],
              last_event_id: "evt-10",
              eof: false,
            };
            return res;
          }
          // Block subsequent polls until unmount
          return await new Promise<SsePollResult>(() => undefined);
        }
        default:
          return null;
      }
    });

    const view = render(<App />);

    // Open Threads drawer
    const threadsBtn = await screen.findByRole("button", { name: /Threads/i });
    await waitFor(() => expect(threadsBtn.textContent).toContain("1"));
    fireEvent.click(threadsBtn);

    expect(await screen.findByText("Existing Thread")).toBeTruthy();

    // Select Existing Thread -> opens Prompter and shows SSE delta + initial message
    fireEvent.click(screen.getByText("Existing Thread"));
    await waitFor(() => {
      expect(screen.getByText("Initial question")).toBeTruthy();
      expect(screen.getByText("Live SSE chunk")).toBeTruthy();
    });

    // Create a new thread
    fireEvent.click(screen.getByRole("button", { name: "+ New Thread" }));
    await waitFor(() => {
      expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_create_thread", expect.objectContaining({
        payload: expect.objectContaining({ provider: "auto", model: "auto" }),
      }));
    });

    // Send prompt on new thread
    const textarea = screen.getByLabelText("Prompt");
    fireEvent.change(textarea, { target: { value: "Check status" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    await waitFor(() => {
      expect(screen.getByText("All systems green.")).toBeTruthy();
    });

    view.unmount();
  });

  it("uses paged reads on thread open and completion, then prepends older messages", async () => {
    const thread = makeThread({ id: "thr-page", title: "Paged Thread" });
    const older = { id: "m-old", role: "user", content: "Older message", created_at: "2026-12-07T17:00:00Z" };
    const latest = { id: "m-new", role: "assistant", content: "Latest message", created_at: "2026-12-07T18:00:00Z" };
    let polls = 0;
    tauriMocks.invoke.mockImplementation(async (cmd, args) => {
      switch (cmd) {
        case "get_daemon_live_view": return makeLiveView();
        case "get_providers": return makeProviders();
        case "get_providers_pacing": return makePacing();
        case "daemon_list_threads": return [thread];
        case "daemon_list_delegates": return [];
        case "daemon_get_thread_page": {
          const request = args as { id: string; cursor: string | null };
          if (request.cursor === "older-1") return { thread: { ...thread, messages: [older] }, older_cursor: null, has_more: false };
          return { thread: { ...thread, messages: [latest] }, older_cursor: "older-1", has_more: true };
        }
        case "daemon_poll_events": {
          polls += 1;
          if (polls === 1) return { frames: [{ id: "evt-done", event: "message", data: JSON.stringify({ type: "thread_message_delta", thread_id: "thr-page", message_id: "m-new", delta: "Latest message", done: true }) }], last_event_id: "evt-done", eof: false };
          return await new Promise<SsePollResult>(() => undefined);
        }
        default: return null;
      }
    });

    render(<App />);
    const threadsBtn = await screen.findByRole("button", { name: /Threads/i });
    await waitFor(() => expect(threadsBtn.textContent).toContain("1"));
    fireEvent.click(threadsBtn);
    fireEvent.click(await screen.findByText("Paged Thread"));
    expect(await screen.findByText("Latest message")).toBeTruthy();
    await waitFor(() => expect(tauriMocks.invoke.mock.calls.filter(([name, args]) => name === "daemon_get_thread_page" && (args as { cursor: string | null }).cursor === null).length).toBeGreaterThanOrEqual(2));
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    expect(await screen.findByText("Older message")).toBeTruthy();
    expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_get_thread_page", { id: "thr-page", cursor: "older-1" });
  });

  it.each([true, false])("releases older paging after a completion refresh (failure=%s)", async (fails) => {
    const thread = makeThread({ id: "thr-race", title: "Race Thread" });
    const latest = { id: "m-latest", role: "assistant", content: "Latest after completion", created_at: "2026-12-07T18:00:00Z" };
    const staleOlder = { id: "m-stale", role: "user", content: "Stale older page", created_at: "2026-12-07T17:00:00Z" };
    let resolveOlder!: (value: unknown) => void;
    let resolvePoll!: (value: SsePollResult) => void;
    let latestRequests = 0;
    tauriMocks.invoke.mockImplementation(async (cmd, args) => {
      switch (cmd) {
        case "get_daemon_live_view": return makeLiveView();
        case "get_providers": return makeProviders();
        case "get_providers_pacing": return makePacing();
        case "daemon_list_threads": return [thread];
        case "daemon_list_delegates": return [];
        case "daemon_get_thread_page": {
          const request = args as { id: string; cursor: string | null };
          if (request.cursor === "older-1") {
            resolvePoll({ frames: [{ id: "evt-race", event: "message", data: JSON.stringify({ type: "thread_message_delta", thread_id: "thr-race", message_id: "m-latest", delta: "", done: true }) }], last_event_id: "evt-race", eof: false });
            return await new Promise((resolve) => { resolveOlder = resolve; });
          }
          latestRequests += 1;
          if (fails && latestRequests === 2) throw new Error("refresh failed");
          return { thread: { ...thread, messages: [latest] }, older_cursor: latestRequests === 1 ? "older-1" : "newer-cursor", has_more: true };
        }
        case "daemon_poll_events": return await new Promise((resolve) => { resolvePoll = resolve; });
        default: return null;
      }
    });

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Threads/i }));
    fireEvent.click(await screen.findByText("Race Thread"));
    expect(await screen.findByText("Latest after completion")).toBeTruthy();
    await waitFor(() => expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_poll_events", expect.anything()));
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    await waitFor(() => expect(resolveOlder).toBeTypeOf("function"));
    await waitFor(() => expect(tauriMocks.invoke.mock.calls.filter(([name, args]) => name === "daemon_get_thread_page" && (args as { cursor: string | null }).cursor === null).length).toBe(2));
    await waitFor(() => expect((screen.getByRole("button", { name: "Load older messages" }) as HTMLButtonElement).disabled).toBe(false));
    resolveOlder({ thread: { ...thread, messages: [staleOlder] }, older_cursor: null, has_more: false });
    await waitFor(() => expect(screen.queryByText("Stale older page")).toBeNull());
    expect(screen.getByText("Latest after completion")).toBeTruthy();
    expect(screen.getByRole("button", { name: "Load older messages" })).toBeTruthy();
  });

  it("keeps loaded history when the completion page overlaps and retains the older cursor", async () => {
    const thread = makeThread({ id: "thr-symmetric-race", title: "Symmetric Race Thread" });
    const beforeRefresh = { id: "m-window-old", role: "user", content: "Window oldest", created_at: "2026-12-07T16:00:00Z" };
    const shiftedLatest = { id: "m-window-new", role: "assistant", content: "Shifted window latest", created_at: "2026-12-07T18:00:00Z" };
    const skippedByShift = { id: "m-skipped", role: "user", content: "Message before shifted window", created_at: "2026-12-07T15:00:00Z" };
    const staleOlder = { id: "m-stale-symmetric", role: "user", content: "Stale pre-refresh page", created_at: "2026-12-07T14:00:00Z" };
    let resolveOlder!: (value: unknown) => void;
    let resolveRefresh!: (value: unknown) => void;
    let resolvePoll!: (value: SsePollResult) => void;
    let olderRequests = 0;
    let latestRequests = 0;
    tauriMocks.invoke.mockImplementation(async (cmd, args) => {
      switch (cmd) {
        case "get_daemon_live_view": return makeLiveView();
        case "get_providers": return makeProviders();
        case "get_providers_pacing": return makePacing();
        case "daemon_list_threads": return [thread];
        case "daemon_list_delegates": return [];
        case "daemon_get_thread_page": {
          const request = args as { id: string; cursor: string | null };
          if (request.cursor === "cursor-before-refresh") {
            olderRequests += 1;
            if (olderRequests > 1) return { thread: { ...thread, messages: [skippedByShift] }, older_cursor: null, has_more: false };
            return await new Promise((resolve) => { resolveOlder = resolve; });
          }
          if (request.cursor === "cursor-after-refresh") {
            return { thread: { ...thread, messages: [skippedByShift] }, older_cursor: null, has_more: false };
          }
          latestRequests += 1;
          if (latestRequests === 1) {
            return { thread: { ...thread, messages: [beforeRefresh, shiftedLatest] }, older_cursor: "cursor-before-refresh", has_more: true };
          }
          return await new Promise((resolve) => { resolveRefresh = resolve; });
        }
        case "daemon_poll_events": return await new Promise((resolve) => { resolvePoll = resolve; });
        default: return null;
      }
    });

    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Threads/i }));
    fireEvent.click(await screen.findByText("Symmetric Race Thread"));
    expect(await screen.findByText("Window oldest")).toBeTruthy();
    await waitFor(() => expect(resolvePoll).toBeTypeOf("function"));

    resolvePoll({
      frames: [{ id: "evt-symmetric", event: "message", data: JSON.stringify({ type: "thread_message_delta", thread_id: "thr-symmetric-race", message_id: "m-window-new", delta: "", done: true }) }],
      last_event_id: "evt-symmetric",
      eof: false,
    });
    await waitFor(() => expect(resolveRefresh).toBeTypeOf("function"));

    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    await waitFor(() => expect(resolveOlder).toBeTypeOf("function"));

    resolveRefresh({
      thread: { ...thread, messages: [shiftedLatest] },
      older_cursor: "cursor-after-refresh",
      has_more: true,
    });
    expect(screen.getByText("Window oldest")).toBeTruthy();
    expect(screen.getByText("Shifted window latest")).toBeTruthy();

    resolveOlder({
      thread: { ...thread, messages: [staleOlder] },
      older_cursor: null,
      has_more: false,
    });
    await waitFor(() => expect(screen.queryByText("Stale pre-refresh page")).toBeNull());
    expect(screen.getByRole("button", { name: "Load older messages" })).toBeTruthy();

    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    expect(await screen.findByText("Message before shifted window")).toBeTruthy();
    expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_get_thread_page", { id: "thr-symmetric-race", cursor: "cursor-before-refresh" });
  });

  it("refreshes the latest page when an older cursor has expired", async () => {
    const thread = makeThread({ id: "thr-expired", title: "Expired Cursor Thread" });
    const latest = { id: "m-refreshed", role: "assistant", content: "Refreshed latest", created_at: "2026-12-07T18:00:00Z" };
    let latestRequests = 0;
    tauriMocks.invoke.mockImplementation(async (cmd, args) => {
      switch (cmd) {
        case "get_daemon_live_view": return makeLiveView();
        case "get_providers": return makeProviders();
        case "get_providers_pacing": return makePacing();
        case "daemon_list_threads": return [thread];
        case "daemon_list_delegates": return [];
        case "daemon_get_thread_page": {
          const request = args as { id: string; cursor: string | null };
          if (request.cursor === "expired") throw new Error("cursor_expired");
          if (request.cursor === "fresh-older") return { thread: { ...thread, messages: [{ id: "m-fresh-old", role: "user", content: "Fresh older", created_at: "2026-12-07T17:00:00Z" }] }, older_cursor: null, has_more: false };
          if (request.cursor === null) {
            latestRequests += 1;
            return { thread: { ...thread, messages: [latest] }, older_cursor: latestRequests === 1 ? "expired" : "fresh-older", has_more: true };
          }
          return { thread: { ...thread, messages: [latest] }, older_cursor: "fresh-older", has_more: true };
        }
        case "daemon_poll_events": return await new Promise<SsePollResult>(() => undefined);
        default: return null;
      }
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Threads/i }));
    fireEvent.click(await screen.findByText("Expired Cursor Thread"));
    expect(await screen.findByText("Refreshed latest")).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    await waitFor(() => expect(tauriMocks.invoke.mock.calls.filter(([name, args]) => name === "daemon_get_thread_page" && (args as { cursor: string | null }).cursor === null).length).toBe(2));
    await waitFor(() => expect(screen.getByRole("button", { name: "Load older messages" })).toBeTruthy());
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    expect(await screen.findByText("Fresh older")).toBeTruthy();
    expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_get_thread_page", { id: "thr-expired", cursor: "fresh-older" });
  });

  it("does not let a stale older-page error overwrite a newer cursor", async () => {
    const thread = makeThread({ id: "thr-error-race", title: "Error Race Thread" });
    let rejectOlder!: (error: Error) => void;
    let latestRequests = 0;
    tauriMocks.invoke.mockImplementation(async (cmd, args) => {
      switch (cmd) {
        case "get_daemon_live_view": return makeLiveView();
        case "get_providers": return makeProviders();
        case "get_providers_pacing": return makePacing();
        case "daemon_list_threads": return [thread];
        case "daemon_list_delegates": return [];
        case "daemon_get_thread_page": {
          const request = args as { id: string; cursor: string | null };
          if (request.cursor === "older-1") {
            return await new Promise((_, reject) => { rejectOlder = reject; });
          }
          latestRequests += 1;
          return { thread: { ...thread, messages: [{ id: "m-current", role: "assistant", content: "Current page", created_at: "2026-12-07T18:00:00Z" }] }, older_cursor: latestRequests === 1 ? "older-1" : "newer-cursor", has_more: true };
        }
        case "daemon_poll_events": return await new Promise<SsePollResult>(() => undefined);
        default: return null;
      }
    });
    render(<App />);
    fireEvent.click(await screen.findByRole("button", { name: /Threads/i }));
    fireEvent.click(await screen.findByText("Error Race Thread"));
    expect(await screen.findByText("Current page")).toBeTruthy();
    fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }));
    await waitFor(() => expect(rejectOlder).toBeTypeOf("function"));
    fireEvent.click(screen.getByText("Error Race Thread"));
    await waitFor(() => expect(tauriMocks.invoke.mock.calls.filter(([name, args]) => name === "daemon_get_thread_page" && (args as { cursor: string | null }).cursor === null).length).toBe(2));
    rejectOlder(new Error("cursor_expired"));
    await waitFor(() => expect(screen.getByRole("button", { name: "Load older messages" })).toBeTruthy());
    fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
    expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_get_thread_page", { id: "thr-error-race", cursor: "newer-cursor" });
  });

  it("launches and cancels a delegate and falls back gracefully when SSE fails", async () => {
    const thread = makeThread({ id: "thr-1", title: "Delegate Host" });
    const delegate: DaemonDelegateRun = {
      id: "del-42",
      parent_thread_id: "thr-1",
      provider: "claude",
      model: "claude-sonnet-4-6",
      state: "working",
      summary: "Scanning logs",
      updated_at: "2026-12-07T18:05:00Z",
    };

    tauriMocks.invoke.mockImplementation(async (cmd) => {
      switch (cmd) {
        case "get_daemon_live_view":
          return makeLiveView();
        case "get_providers":
          return makeProviders();
        case "get_providers_pacing":
          return makePacing();
        case "daemon_list_threads":
          return [thread];
        case "daemon_list_delegates":
          return [];
        case "daemon_poll_events":
          throw new Error("daemon HTTP disabled");
        case "daemon_create_delegate":
          return { delegate };
        case "daemon_cancel_delegate":
          return { ...delegate, state: "cancelled" };
        default:
          return null;
      }
    });

    render(<App />);

    const threadsBtn = await screen.findByRole("button", { name: /Threads/i });
    await waitFor(() => expect(threadsBtn.textContent).toContain("1"));
    fireEvent.click(threadsBtn);

    // Graceful SSE fallback notice
    await waitFor(() => {
      expect(screen.getByText("Live SSE unavailable; using fallback")).toBeTruthy();
    });

    // Launch delegate
    const delegateInput = screen.getByLabelText("Delegate prompt");
    fireEvent.change(delegateInput, { target: { value: "Scan logs" } });
    fireEvent.click(screen.getByRole("button", { name: "Delegate" }));

    await waitFor(() => {
      expect(screen.getByText("Scanning logs")).toBeTruthy();
    });

    // Cancel delegate
    fireEvent.click(screen.getByRole("button", { name: "Cancel Scanning logs" }));
    await waitFor(() => {
      expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_cancel_delegate", {
        id: "del-42",
        reason: null,
      });
      expect(screen.getByText("Cancelled")).toBeTruthy();
    });
  });

  it("surfaces prompt errors cleanly without losing the draft", async () => {
    const thread = makeThread({ id: "thr-1", title: "Error Thread" });
    tauriMocks.invoke.mockImplementation(async (cmd) => {
      switch (cmd) {
        case "get_daemon_live_view":
          return makeLiveView();
        case "get_providers":
          return makeProviders();
        case "get_providers_pacing":
          return makePacing();
        case "daemon_list_threads":
          return [thread];
        case "daemon_list_delegates":
          return [];
        case "daemon_get_thread_page":
          return { thread, older_cursor: null, has_more: false };
        case "daemon_append_thread_message":
          return {
            message: { id: "m-1", role: "user", content: "Fail me", created_at: "2026-12-07T18:00:00Z" },
            thread,
          };
        case "daemon_get_toggles":
          return { toggles: { provider_granularity: {} } };
        case "daemon_harness_prompt":
          throw {
            code: "http_error",
            daemon_code: "upstream_unavailable",
            next_action: "verify_outcome",
            message: "Harness busy: TEST_PROVIDER_SECRET",
            stack: "at upstreamHandler",
          };
        case "daemon_poll_events":
          return await new Promise<SsePollResult>(() => undefined);
        default:
          return null;
      }
    });

    render(<App />);

    const threadsBtn = await screen.findByRole("button", { name: /Threads/i });
    await waitFor(() => expect(threadsBtn.textContent).toContain("1"));
    fireEvent.click(threadsBtn);
    fireEvent.click(screen.getByText("Error Thread"));

    const textarea = await screen.findByLabelText("Prompt");
    fireEvent.change(textarea, { target: { value: "Fail me" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));

    await waitFor(() => {
      expect(screen.getAllByText(/The model provider was unavailable after dispatch/).length).toBeGreaterThan(0);
    });
    expect(document.body.textContent).not.toMatch(/TEST_PROVIDER_SECRET|upstreamHandler/);
    expect((textarea as HTMLTextAreaElement).value).toBe("Fail me");
  });
});

describe("App delegate draft binding to parent thread", () => {
  beforeEach(() => {
    localStorage.setItem(
      "fw_desktop_onboarding_v1",
      JSON.stringify({ completed: true, skipped: false, mode: "vibe" }),
    );
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockReset();
  });

  afterEach(() => {
    cleanup();
  });

  function setupTwoParentDaemon(
    onCreateDelegate: (payload: Record<string, unknown>) => Promise<{ delegate: DaemonDelegateRun }>,
  ) {
    const threadA = makeThread({
      id: "thr-a",
      title: "Thread Alpha",
      updated_at: "2026-12-07T18:02:00Z",
    });
    const threadB = makeThread({
      id: "thr-b",
      title: "Thread Beta",
      updated_at: "2026-12-07T18:01:00Z",
    });
    const launchRequests: Array<Record<string, unknown>> = [];

    tauriMocks.invoke.mockImplementation(async (cmd, args) => {
      switch (cmd) {
        case "get_daemon_live_view":
          return makeLiveView();
        case "get_providers":
          return makeProviders();
        case "get_providers_pacing":
          return makePacing();
        case "daemon_list_threads":
          return [threadA, threadB];
        case "daemon_list_delegates":
          return [];
        case "daemon_get_thread_page": {
          const id = (args as { id: string }).id;
          return { thread: id === "thr-a" ? threadA : threadB, older_cursor: null, has_more: false };
        }
        case "daemon_poll_events":
          return await new Promise<SsePollResult>(() => undefined);
        case "daemon_create_delegate": {
          const payload = (args as { payload: Record<string, unknown> }).payload;
          launchRequests.push(payload);
          return await onCreateDelegate(payload);
        }
        default:
          return null;
      }
    });

    return { launchRequests };
  }

  it("isolates drafts per parent thread, shows active parent title, and preserves A draft after launching B", async () => {
    const { launchRequests } = setupTwoParentDaemon(async (payload) => ({
      delegate: {
        id: "del-b-1",
        parent_thread_id: String(payload.parent_thread_id),
        provider: "claude",
        model: "claude-sonnet-4-6",
        state: "working",
        summary: "Beta delegate running",
        updated_at: "2026-12-07T18:05:00Z",
      },
    }));

    render(<App />);

    const threadsBtn = await screen.findByRole("button", { name: /Threads/i });
    await waitFor(() => expect(threadsBtn.textContent).toContain("2"));
    fireEvent.click(threadsBtn);

    // Thread Alpha is initially selected (newest updated_at)
    const delegateInput = (await screen.findByLabelText("Delegate prompt")) as HTMLInputElement;
    expect(document.querySelector(".threads-delegate-parent-title")?.textContent).toContain("Thread Alpha");

    fireEvent.change(delegateInput, { target: { value: "Secret Alpha draft" } });
    expect(delegateInput.value).toBe("Secret Alpha draft");

    // Switch to Thread Beta -> draft resets to Beta's empty draft & title updates
    fireEvent.click(screen.getByText("Thread Beta"));
    await waitFor(() => {
      expect(document.querySelector(".threads-delegate-parent-title")?.textContent).toContain("Thread Beta");
    });
    expect((screen.getByLabelText("Delegate prompt") as HTMLInputElement).value).toBe("");

    fireEvent.change(screen.getByLabelText("Delegate prompt"), { target: { value: "Beta task only" } });
    fireEvent.click(screen.getByRole("button", { name: "Delegate" }));

    await waitFor(() => {
      expect(screen.getAllByText("Beta delegate running").length).toBeGreaterThan(0);
    });

    expect(launchRequests).toHaveLength(1);
    expect(launchRequests[0].parent_thread_id).toBe("thr-b");
    expect(launchRequests[0].prompt).toBe("Beta task only");
    expect(JSON.stringify(launchRequests[0])).not.toContain("Secret Alpha draft");
    expect((screen.getByLabelText("Delegate prompt") as HTMLInputElement).value).toBe("");

    // Switch back to Thread Alpha -> A's draft remains intact
    fireEvent.click(screen.getByText("Thread Alpha"));
    await waitFor(() => {
      expect(document.querySelector(".threads-delegate-parent-title")?.textContent).toContain("Thread Alpha");
    });
    expect((screen.getByLabelText("Delegate prompt") as HTMLInputElement).value).toBe("Secret Alpha draft");
  });

  it("preserves the delegate draft when launch fails", async () => {
    setupTwoParentDaemon(async () => {
      throw new Error("Delegate spawn rejected");
    });

    render(<App />);

    const threadsBtn = await screen.findByRole("button", { name: /Threads/i });
    await waitFor(() => expect(threadsBtn.textContent).toContain("2"));
    fireEvent.click(threadsBtn);

    const delegateInput = (await screen.findByLabelText("Delegate prompt")) as HTMLInputElement;
    fireEvent.change(delegateInput, { target: { value: "Keep me on failure" } });
    fireEvent.click(screen.getByRole("button", { name: "Delegate" }));

    await waitFor(() => {
      expect(screen.getByText("Delegate spawn rejected")).toBeTruthy();
    });
    expect((screen.getByLabelText("Delegate prompt") as HTMLInputElement).value).toBe("Keep me on failure");
  });

  it("preserves a newer replacement draft edited in the same thread while the first launch is in flight", async () => {
    let resolveFirstLaunch!: (value: { delegate: DaemonDelegateRun }) => void;
    const firstLaunchPromise = new Promise<{ delegate: DaemonDelegateRun }>((resolve) => {
      resolveFirstLaunch = resolve;
    });

    setupTwoParentDaemon(async () => await firstLaunchPromise);

    render(<App />);

    const threadsBtn = await screen.findByRole("button", { name: /Threads/i });
    await waitFor(() => expect(threadsBtn.textContent).toContain("2"));
    fireEvent.click(threadsBtn);

    const delegateInput = (await screen.findByLabelText("Delegate prompt")) as HTMLInputElement;
    fireEvent.change(delegateInput, { target: { value: "First launch draft" } });
    fireEvent.click(screen.getByRole("button", { name: "Delegate" }));

    // While first launch is still in flight, edit a replacement draft in the same thread
    await waitFor(() => {
      expect(screen.getByRole("button", { name: "Launching…" })).toBeTruthy();
    });
    expect(delegateInput.disabled).toBe(false);
    fireEvent.change(delegateInput, { target: { value: "Newer replacement draft" } });
    expect(delegateInput.value).toBe("Newer replacement draft");

    // Resolve the delayed first launch acknowledgment
    resolveFirstLaunch({
      delegate: {
        id: "del-a-1",
        parent_thread_id: "thr-a",
        provider: "claude",
        model: "claude-sonnet-4-6",
        state: "working",
        summary: "Alpha delegate running",
        updated_at: "2026-12-07T18:05:00Z",
      },
    });

    await waitFor(() => {
      expect(screen.getByText("Alpha delegate running")).toBeTruthy();
    });
    expect((screen.getByLabelText("Delegate prompt") as HTMLInputElement).value).toBe("Newer replacement draft");
  });
});

describe("App delegate roster recovery", () => {
  beforeEach(() => {
    localStorage.setItem(
      "fw_desktop_onboarding_v1",
      JSON.stringify({ completed: true, skipped: false, mode: "vibe" }),
    );
    tauriMocks.isTauri.mockReturnValue(true);
    tauriMocks.invoke.mockReset();
  });

  afterEach(() => {
    cleanup();
  });

  it("hydrates persisted delegates under recorded parents on cold start, recovers missed completion after stream_reset, preserves newer in-flight SSE events, and resolves unseen delegates by ID", async () => {
    const threadA = makeThread({
      id: "thr-a",
      title: "Thread Alpha",
      updated_at: "2026-12-07T18:02:00Z",
    });
    const threadB = makeThread({
      id: "thr-b",
      title: "Thread Beta",
      updated_at: "2026-12-07T18:01:00Z",
    });

    const delAWorking: DaemonDelegateRun = {
      id: "del-a",
      parent_thread_id: "thr-a",
      provider: "claude",
      model: "claude-sonnet-4-6",
      state: "working",
      summary: "Alpha running",
      updated_at: "2026-12-07T18:03:00Z",
    };
    const delBCompleted: DaemonDelegateRun = {
      id: "del-b",
      parent_thread_id: "thr-b",
      provider: "codex",
      model: "gpt-5.3-codex",
      state: "completed",
      summary: "Beta finished",
      updated_at: "2026-12-07T18:03:05Z",
    };
    const delACompletedFromGap: DaemonDelegateRun = {
      ...delAWorking,
      state: "completed",
      summary: "Alpha missed completion",
      updated_at: "2026-12-07T18:04:00Z",
    };
    const delUnseenOnB: DaemonDelegateRun = {
      id: "del-unseen",
      parent_thread_id: "thr-b",
      provider: "bonsai",
      model: "bonsai-2.5-27b",
      state: "working",
      summary: "Unseen delegate on Beta",
      updated_at: "2026-12-07T18:04:30Z",
    };

    let listDelegatesCall = 0;
    let currentDelA = delAWorking;
    let resolveDelayedSnapshot!: (runs: DaemonDelegateRun[]) => void;
    const delayedSnapshotPromise = new Promise<DaemonDelegateRun[]>((resolve) => {
      resolveDelayedSnapshot = resolve;
    });

    const pollQueue: Array<(res: SsePollResult) => void> = [];
    const nextPollResult = () =>
      new Promise<SsePollResult>((resolve) => {
        pollQueue.push(resolve);
      });

    tauriMocks.invoke.mockImplementation(async (cmd, args) => {
      switch (cmd) {
        case "get_daemon_live_view":
          return makeLiveView();
        case "get_providers":
          return makeProviders();
        case "get_providers_pacing":
          return makePacing();
        case "daemon_list_threads":
          return [threadA, threadB];
        case "daemon_list_delegates": {
          listDelegatesCall += 1;
          if (listDelegatesCall === 1) {
            return [delAWorking, delBCompleted];
          }
          if (listDelegatesCall === 2) {
            // Replay gap recovery snapshot: del-a completed while disconnected.
            currentDelA = delACompletedFromGap;
            return [delACompletedFromGap, delBCompleted];
          }
          // Third snapshot (during second stream_reset) stays pending so we can inject a newer SSE event.
          return await delayedSnapshotPromise;
        }
        case "daemon_get_thread_page": {
          const id = (args as { id: string }).id;
          return { thread: id === "thr-a" ? threadA : threadB, older_cursor: null, has_more: false };
        }
        case "daemon_get_delegate": {
          const id = (args as { id: string }).id;
          if (id === "del-a") return currentDelA;
          if (id === "del-unseen") return delUnseenOnB;
          return delBCompleted;
        }
        case "daemon_poll_events":
          return await nextPollResult();
        default:
          return null;
      }
    });

    render(<App />);

    // 1. Cold start: both persisted delegates appear under their recorded parents, with zero duplicates.
    const threadsBtn = await screen.findByRole("button", { name: /Threads/i });
    await waitFor(() => expect(threadsBtn.textContent).toContain("4"));
    fireEvent.click(threadsBtn);

    await waitFor(() => {
      expect(document.querySelector('[data-child-list-for="thr-a"] [data-thread-id="del-a"]')).toBeTruthy();
      expect(document.querySelector('[data-child-list-for="thr-b"] [data-thread-id="del-b"]')).toBeTruthy();
    });
    expect(document.querySelectorAll('[data-thread-id="del-a"]')).toHaveLength(1);
    expect(document.querySelectorAll('[data-thread-id="del-b"]')).toHaveLength(1);
    expect(document.querySelector('[data-child-list-for="thr-a"]')?.textContent).toContain("Alpha running");
    expect(document.querySelector('[data-child-list-for="thr-a"]')?.textContent).not.toContain("Beta finished");
    expect(document.querySelector('[data-child-list-for="thr-b"]')?.textContent).toContain("Beta finished");
    expect(document.querySelector('[data-child-list-for="thr-b"]')?.textContent).not.toContain("Alpha running");
    expect(document.querySelector('[data-thread-id="del-a"] [data-status]')?.getAttribute("data-status")).toBe("working");
    expect(document.querySelector('[data-thread-id="del-b"] [data-status]')?.getAttribute("data-status")).toBe("completed");

    // 2. Replay gap (stream_reset): del-a missed a completion during disconnect and recovers terminal state.
    await waitFor(() => expect(pollQueue.length).toBeGreaterThanOrEqual(1));
    pollQueue.shift()!({
      frames: [{ id: "10", event: "stream_reset", data: JSON.stringify({ reason: "replay_gap" }) }],
      last_event_id: "10",
      eof: false,
    });

    await waitFor(() => {
      expect(document.querySelector('[data-thread-id="del-a"] [data-status]')?.getAttribute("data-status")).toBe("completed");
      expect(document.querySelector('[data-child-list-for="thr-a"]')?.textContent).toContain("Alpha missed completion");
    });
    expect(document.querySelectorAll('[data-thread-id="del-a"]')).toHaveLength(1);

    // 3. Unseen delegate arrives via SSE while Thread Alpha is selected: must fetch by ID and file under Thread Beta.
    await waitFor(() => expect(pollQueue.length).toBeGreaterThanOrEqual(1));
    pollQueue.shift()!({
      frames: [
        {
          id: "11",
          event: "delegate_state_changed",
          data: JSON.stringify({
            type: "delegate_state_changed",
            task_id: "del-unseen",
            state: "working",
            summary: "Unseen delegate on Beta",
          }),
        },
      ],
      last_event_id: "11",
      eof: false,
    });

    await waitFor(() => {
      expect(tauriMocks.invoke).toHaveBeenCalledWith("daemon_get_delegate", { id: "del-unseen" });
      expect(document.querySelector('[data-child-list-for="thr-b"] [data-thread-id="del-unseen"]')).toBeTruthy();
    });
    expect(document.querySelector('[data-child-list-for="thr-a"] [data-thread-id="del-unseen"]')).toBeNull();
    expect(document.querySelectorAll('[data-thread-id="del-unseen"]')).toHaveLength(1);
    expect(document.querySelector('[data-child-list-for="thr-b"]')?.textContent).toContain("Unseen delegate on Beta");

    // 4. Newer SSE event injected while snapshot load is in flight must survive stale snapshot resolution.
    await waitFor(() => expect(pollQueue.length).toBeGreaterThanOrEqual(1));
    pollQueue.shift()!({
      frames: [{ id: "12", event: "stream_reset", data: JSON.stringify({ reason: "reconnect" }) }],
      last_event_id: "12",
      eof: false,
    });

    // Wait for the 3rd daemon_list_delegates snapshot call to start (still pending).
    await waitFor(() => expect(listDelegatesCall).toBe(3));

    // Inject a newer SSE event for del-a while snapshot #3 is still in flight.
    currentDelA = {
      ...delAWorking,
      state: "cancelled",
      summary: "Live cancel wins",
      updated_at: "2026-12-07T18:05:00Z",
    };
    await waitFor(() => expect(pollQueue.length).toBeGreaterThanOrEqual(1));
    pollQueue.shift()!({
      frames: [
        {
          id: "13",
          event: "delegate_state_changed",
          data: JSON.stringify({
            type: "delegate_state_changed",
            task_id: "del-a",
            state: "cancelled",
            summary: "Live cancel wins",
          }),
        },
      ],
      last_event_id: "13",
      eof: false,
    });
    await waitFor(() => {
      expect(document.querySelector('[data-thread-id="del-a"] [data-status]')?.getAttribute("data-status")).toBe("cancelled");
      expect(document.querySelector('[data-child-list-for="thr-a"]')?.textContent).toContain("Live cancel wins");
    });

    // Now resolve the stale snapshot #3 with older "working" state for del-a.
    resolveDelayedSnapshot([delAWorking, delBCompleted]);
    await waitFor(() => {
      expect(document.querySelector('[data-thread-id="del-a"] [data-status]')?.getAttribute("data-status")).toBe("cancelled");
    });
    expect(document.querySelector('[data-child-list-for="thr-a"]')?.textContent).toContain("Live cancel wins");
    expect(document.querySelector('[data-child-list-for="thr-a"]')?.textContent).not.toContain("Alpha running");
  });
});
