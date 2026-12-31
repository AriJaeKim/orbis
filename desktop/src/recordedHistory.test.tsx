// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { readWorkspaceSummaries } from "./workspaceSnapshots";
import { DEMO_PROVIDERS_PACING } from "./demo";

const invoke = vi.hoisted(() => vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>());
vi.mock("@tauri-apps/api/core", () => ({
  Channel: class { onmessage: ((msg: unknown) => void) | null = null; },
  isTauri: () => true,
  invoke,
}));

type StreamChannel = { onmessage: ((msg: unknown) => void) | null };

const now = new Date().toISOString();
const row = { id: "one", title: "Loaded thread", model: "auto", provider: "auto",
  created_at: now, updated_at: now, message_count: 49 };
function summaries(id: string, cursor: string | null = null) {
  return { schema_version: 1, threads: [{ ...row, id, title: "Thread " + id }],
    next_cursor: cursor, has_more: Boolean(cursor) };
}
function page(start: number, end: number) {
  return { thread: { ...row, messages: Array.from({ length: end - start + 1 }, (_, i) => ({
    id: "m" + (i + start), content: "History " + (i + start), role: "assistant", created_at: now,
  })) }, older_cursor: start > 1 ? "before-" + start : null, has_more: start > 1 };
}

beforeEach(() => {
  localStorage.setItem("fw_desktop_onboarding_v1", JSON.stringify({ completed: true, skipped: false, mode: "vibe" }));
  vi.stubGlobal("fetch", vi.fn().mockRejectedValue(new Error("No network")));
  invoke.mockReset();
});
afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
  localStorage.clear();
  sessionStorage.clear();
});

function serve(scan: (cursor: unknown) => unknown, afterSend = () => page(32, 51)) {
  let sent = false;
  const reads: unknown[] = [];
  invoke.mockImplementation(async (cmd, args) => {
    switch (cmd) {
      case "get_daemon_live_view": return { source: "live", fallback_reason: null, status: {
        pid: 123, interval_s: 60, updated_at: now, snapshot_at: now, level: "OK",
        weekly_pct: 20, weekly_elapsed_pct: 30, session_pct: 10, meters: {},
      }, providers: null, pacing: null, snapshot: null };
      case "get_providers": return { config_found: true, meters: [], providers: [] };
      case "get_providers_pacing": return DEMO_PROVIDERS_PACING;
      case "daemon_list_thread_summaries": return scan(args?.cursor);
      case "daemon_list_delegates": return [];
      case "daemon_stream_events": return undefined;
      case "daemon_web_prompt": sent = true; return { ok: true };
      case "daemon_get_thread_page":
        reads.push(args?.cursor);
        if (args?.cursor === "before-30") return page(2, 29);
        if (args?.cursor === "before-2") return page(1, 1);
        return sent ? afterSend() : page(30, 49);
      default: return null;
    }
  });
  return reads;
}

it("reconciles a recorded completion once with 48 loaded messages and continues from the original cursor", async () => {
  const reads = serve(() => summaries("one"));
  render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  // The button mounts with the lazy Prompter list, whose first cold transform can outlast the 1 s default.
  fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }, { timeout: 4000 }));
  expect(await screen.findByText("History 2")).toBeTruthy();
  fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "send" } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  expect(await screen.findByText("History 51")).toBeTruthy();
  expect(screen.getByText("History 2")).toBeTruthy();
  expect(screen.getAllByText("History 49")).toHaveLength(1);
  fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
  expect(await screen.findByText("History 1")).toBeTruthy();
  expect(reads).toEqual([null, "before-30", null, "before-2"]);
  expect(invoke.mock.calls.some(([cmd]) => cmd === "daemon_get_thread")).toBe(false);
});

it("keeps a confirmed send and retries only the history read without disturbing the next draft", async () => {
  const afterSend = vi.fn(() => page(32, 51)).mockImplementationOnce(() => { throw new Error("offline"); });
  const reads = serve(() => summaries("one"), afterSend);
  render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }, { timeout: 4000 }));
  expect(await screen.findByText("History 2")).toBeTruthy();
  const draft = screen.getByLabelText("Prompt");
  fireEvent.change(draft, { target: { value: "Run once" } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  const refresh = await screen.findByRole("button", { name: "Refresh thread history" });
  expect(screen.getByText("Prompt accepted.")).toBeTruthy();
  expect(screen.getByText("History 49")).toBeTruthy();
  expect(draft).toHaveProperty("value", "");
  expect(screen.queryByRole("button", { name: "Restore draft" })).toBeNull();
  const pendingKeys = () => Object.keys(sessionStorage).filter(key => key.startsWith("orbis.pendingTurn."));
  expect(pendingKeys()).toHaveLength(1);
  fireEvent.change(draft, { target: { value: "Next draft" } });
  fireEvent.click(refresh);
  expect(await screen.findByText("History 51")).toBeTruthy();
  expect(screen.getByText("History 2")).toBeTruthy();
  expect(pendingKeys()).toEqual([]);
  expect(draft).toHaveProperty("value", "Next draft");
  expect(screen.queryByRole("button", { name: "Refresh thread history" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
  expect(await screen.findByText("History 1")).toBeTruthy();
  expect(reads).toEqual([null, "before-30", null, null, "before-2"]);
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "daemon_web_prompt")).toHaveLength(1);
});

it.each([false, true])("sends a queued identical prompt only after its predecessor reconciles (blocked: %s)", async blocked => {
  const afterSend = vi.fn(() => page(32, 51));
  const offline = () => { throw new Error("offline"); };
  afterSend.mockImplementationOnce(offline);
  if (blocked) afterSend.mockImplementationOnce(offline);
  serve(() => summaries("one"), afterSend);
  const original = invoke.getMockImplementation()!;
  const posts: Record<string, unknown>[] = [];
  let release!: () => void;
  invoke.mockImplementation(async (cmd, args) => {
    if (cmd === "daemon_web_prompt") {
      posts.push(args?.payload as Record<string, unknown>);
      if (posts.length === 1) await new Promise<void>(resolve => { release = resolve; });
    }
    return original(cmd, args);
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  await screen.findByText("History 49", {}, { timeout: 4000 });
  const draft = screen.getByLabelText("Prompt");
  const type = () => fireEvent.change(draft, { target: { value: "continue" } });
  type();
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  await waitFor(() => expect(posts).toHaveLength(1));
  type();
  fireEvent.click(screen.getByRole("button", { name: "Queue" }));
  await act(async () => release());
  if (blocked) {
    await waitFor(() => expect(draft).toHaveProperty("value", "continue"));
    expect(posts).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Refresh thread history" }));
    await screen.findByText("History 51");
    expect(draft).toHaveProperty("value", "continue");
    expect(posts).toHaveLength(1);
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
  }
  await waitFor(() => expect(posts).toHaveLength(2));
  expect(posts.map(body => body.prompt)).toEqual(["continue", "continue"]);
  expect(posts[1].client_request_id).not.toBe(posts[0].client_request_id);
  expect(draft).toHaveProperty("value", "");
  expect(afterSend).toHaveBeenCalledTimes(blocked ? 4 : 3);
});

it("shows a repaired receipt before the repeated prompt posts and keeps it when that send fails", async () => {
  const afterSend = vi.fn(() => page(32, 51)).mockImplementationOnce(() => { throw new Error("offline"); });
  serve(() => summaries("one"), afterSend);
  const original = invoke.getMockImplementation()!;
  const content = "Track the recovered run.";
  const ids: unknown[] = [];
  let fail!: (error: Error) => void;
  invoke.mockImplementation(async (cmd, args) => {
    if (cmd === "daemon_web_prompt") {
      ids.push((args?.payload as Record<string, unknown>).client_request_id);
      if (ids.length === 2) return new Promise((_, reject) => { fail = reject; });
      await original(cmd, args);
      return { ok: true, replayed: true, run_id: "recovered", reply: content };
    }
    if (cmd === "daemon_append_thread_message") return {
      message: { ...(args?.payload as Record<string, unknown>), created_at: now },
      receipt: { thread_id: row.id, updated_at: now, message_count: 52 },
    };
    return original(cmd, args);
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  await screen.findByText("History 49", {}, { timeout: 4000 });
  const draft = screen.getByLabelText("Prompt");
  const submit = () => {
    fireEvent.change(draft, { target: { value: "Run again" } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
  };
  submit();
  await screen.findByRole("button", { name: "Refresh thread history" });
  submit();
  await waitFor(() => expect(ids).toHaveLength(2));
  expect(ids[1]).not.toBe(ids[0]);
  expect(await screen.findByText(content)).toBeTruthy();
  await act(async () => fail(new Error("second send failed")));
  await waitFor(() => expect(draft).toHaveProperty("value", "Run again"));
  expect(screen.getAllByText(content)).toHaveLength(1);
  expect(screen.getByText("History 51")).toBeTruthy();
  expect(screen.queryByRole("button", { name: "Refresh thread history" })).toBeNull();
  expect(afterSend).toHaveBeenCalledTimes(2);
});

it.each(["read", "append", "acknowledgement", "rollover"])("repairs the same launch receipt after a failed %s and remount", async failure => {
  const saved = page(30, 49);
  const afterSend = vi.fn(() => saved);
  if (failure === "read") afterSend.mockImplementationOnce(() => { throw new Error("read failed"); });
  serve(() => summaries("one"), afterSend);
  const original = invoke.getMockImplementation()!;
  const content = "Track run example in Workers.";
  const ids: unknown[] = [];
  let requestId: unknown;
  invoke.mockImplementation(async (cmd, args) => {
    if (cmd === "daemon_web_prompt") {
      await original(cmd, args);
      requestId = (args?.payload as Record<string, unknown>).client_request_id;
      return { ok: true, replayed: true, run_id: "example", reply: content };
    }
    if (cmd !== "daemon_append_thread_message") return original(cmd, args);
    const payload = args?.payload as Record<string, unknown>;
    ids.push(payload.id);
    if (failure === "rollover") {
      // The write succeeded but a later page no longer contains the receipt.
      if (ids.length === 1) throw new Error("lost append acknowledgement");
      throw { code: "http_error", http_status: 409 };
    }
    if (failure === "acknowledgement") {
      saved.thread.messages.push({ id: String(payload.id), role: "assistant", content, created_at: now });
      throw new Error("lost response");
    }
    if (failure === "append" && ids.length === 1) throw new Error("append failed");
    return {
      message: { ...payload, created_at: now },
      receipt: { thread_id: row.id, updated_at: now, message_count: 50 },
    };
  });
  const app = render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  await screen.findByText("History 49", {}, { timeout: 4000 });
  fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "Start once" } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  await screen.findByRole("button", { name: "Refresh thread history" });
  expect(requestId).toEqual(expect.any(String));
  expect(ids).toEqual(failure === "read" ? [] : [requestId]);
  app.unmount();
  render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  await screen.findByText("History 49");
  if (failure === "rollover") afterSend.mockReturnValueOnce(page(32, 51));
  fireEvent.click(await screen.findByRole("button", { name: "Refresh thread history" }));
  expect(await screen.findByText(failure === "rollover" ? "History 51" : content)).toBeTruthy();
  expect(ids).toEqual(failure === "append" || failure === "rollover" ? [requestId, requestId] : [requestId]);
  expect(afterSend).toHaveBeenCalledTimes(3);
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "daemon_web_prompt")).toHaveLength(1);
  expect(screen.queryByRole("button", { name: "Refresh thread history" })).toBeNull();
  expect(Object.keys(sessionStorage).filter(key => key.startsWith("orbis.pendingTurn."))).toEqual([]);
});

it("lets a remounted App recover an append that finished after its initial page loaded", async () => {
  const afterSend = vi.fn(() => page(30, 49));
  serve(() => summaries("one"), afterSend);
  const original = invoke.getMockImplementation()!;
  const content = "Track the original run.";
  let finish!: () => void;
  invoke.mockImplementation(async (cmd, args) => {
    if (cmd === "daemon_web_prompt") {
      await original(cmd, args);
      return { ok: true, replayed: true, run_id: "original", reply: content };
    }
    if (cmd !== "daemon_append_thread_message") return original(cmd, args);
    const { id } = args?.payload as { id: string };
    await new Promise<void>(resolve => { finish = resolve; });
    const message = { id, role: "assistant", content, created_at: now };
    const latest = page(30, 49);
    latest.thread.messages.push(message);
    afterSend.mockReturnValue(latest);
    return { message, receipt: { thread_id: row.id, updated_at: now, message_count: 50 } };
  });
  const first = render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  await screen.findByText("History 49", {}, { timeout: 4000 });
  fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "Start a run" } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  await waitFor(() => expect(finish).toBeTypeOf("function"));
  first.unmount();
  render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  await screen.findByText("History 49");
  await act(async () => finish());
  expect(screen.queryByText(content)).toBeNull();
  fireEvent.click(await screen.findByRole("button", { name: "Refresh thread history" }));
  expect(await screen.findByText(content)).toBeTruthy();
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "daemon_append_thread_message")).toHaveLength(1);
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "daemon_web_prompt")).toHaveLength(1);
  expect(screen.queryByRole("button", { name: "Refresh thread history" })).toBeNull();
});

it("merges a generic retry after a transient completion read failure, preserving the older cursor", async () => {
  const reads = serve(() => summaries("one"));
  const original = invoke.getMockImplementation()!;
  let poll!: (value: unknown) => void;
  let latest = 0;
  invoke.mockImplementation(async (cmd, args) => {
    if (cmd === "daemon_stream_events") {
      const ch = args?.onEvent as StreamChannel;
      poll = (value) => ch.onmessage?.({ type: "batch", ...(value as object) });
      return undefined;
    }
    if (cmd === "daemon_get_thread_page" && !args?.cursor) {
      latest++;
      if (latest === 2) throw new Error("transient failure");
      if (latest === 3) return page(32, 51);
    }
    return original(cmd, args);
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  fireEvent.click(await screen.findByRole("button", { name: "Load older messages" }, { timeout: 4000 }));
  await screen.findByText("History 2");
  await waitFor(() => expect(poll).toBeTypeOf("function"));
  poll({ frames: [{ id: "event", event: "message", data: JSON.stringify({
    type: "thread_message_delta", thread_id: row.id, message_id: "m49", delta: "", done: true,
  }) }], last_event_id: "event", eof: false });
  fireEvent.click(await screen.findByRole("button", { name: "Refresh thread history" }));
  expect(await screen.findByText("History 51")).toBeTruthy();
  expect(screen.getByText("History 2")).toBeTruthy();
  expect(screen.getAllByText("History 49")).toHaveLength(1);
  expect(screen.queryByRole("button", { name: "Refresh thread history" })).toBeNull();
  fireEvent.click(screen.getByRole("button", { name: "Load older messages" }));
  expect(await screen.findByText("History 1")).toBeTruthy();
  expect(reads).toEqual([null, "before-30", "before-2"]);
  expect(invoke.mock.calls.some(([cmd]) => cmd === "daemon_web_prompt")).toBe(false);
});

it("keeps an in-flight completion page valid when a confirmed prompt's own read fails", async () => {
  serve(() => summaries("one"), () => { throw new Error("read failed"); });
  const original = invoke.getMockImplementation()!;
  let poll!: (value: unknown) => void;
  let finish!: (value: unknown) => void;
  let count = 0;
  invoke.mockImplementation(async (cmd, args) => {
    if (cmd === "daemon_stream_events") {
      const ch = args?.onEvent as StreamChannel;
      poll = (value) => ch.onmessage?.({ type: "batch", ...(value as object) });
      return undefined;
    }
    if (cmd === "daemon_get_thread_page" && ++count === 2) return new Promise(resolve => { finish = resolve; });
    return original(cmd, args);
  });
  render(<App />);
  fireEvent.click(await screen.findByRole("tab", { name: "Chat" }));
  await screen.findByText("History 49", {}, { timeout: 4000 });
  await waitFor(() => expect(poll).toBeTypeOf("function"));
  poll({ frames: [{ id: "event", event: "message", data: JSON.stringify({
    type: "thread_message_delta", thread_id: row.id, message_id: "m49", delta: "", done: true,
  }) }], last_event_id: "event", eof: false });
  await waitFor(() => expect(finish).toBeTypeOf("function"));
  fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "Send once" } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  await screen.findByRole("button", { name: "Refresh thread history" });
  await act(async () => finish(page(32, 51)));
  expect(await screen.findByText("History 51")).toBeTruthy();
  invoke.mockImplementation(async (cmd, args) => cmd === "daemon_get_thread_page" ? page(32, 51) : original(cmd, args));
  fireEvent.click(screen.getByRole("button", { name: "Refresh thread history" }));
  await waitFor(() => expect(screen.queryByRole("button", { name: "Refresh thread history" })).toBeNull());
});

it("restarts from the beginning once and only trusts the complete replacement scan", async () => {
  invoke.mockResolvedValueOnce(summaries("old", "cursor"))
    .mockRejectedValueOnce({ code: "http_error", daemon_code: "cursor_expired" })
    .mockResolvedValueOnce(summaries("new", "cursor"))
    .mockResolvedValueOnce(summaries("last"));
  const result = await readWorkspaceSummaries(() => true);
  expect(result.error).toBeNull();
  expect(result.rows.map(item => item.id)).toEqual(["new", "last"]);
  expect(invoke.mock.calls.map(([, args]) => args?.cursor)).toEqual([null, "cursor", null, "cursor"]);
});

it("keeps both partial prefixes on repeated 409 and lets the user retry the list", async () => {
  let scans = 0;
  serve(cursor => {
    if (cursor) throw { status: 409 };
    scans++;
    return scans > 2 ? summaries("done") : summaries("prefix" + scans, "more");
  });
  render(<App initialView="chats" />);
  fireEvent.click(await screen.findByRole("button", { name: /Threads/i }));
  const retry = await screen.findByRole("button", { name: "Retry thread list" });
  expect(await screen.findByText("Thread prefix1", { selector: ".threads-row-title" })).toBeTruthy();
  expect(screen.getByText("Thread prefix2")).toBeTruthy();
  expect(scans).toBe(2);
  fireEvent.click(retry);
  expect(await screen.findByText("Thread done", { selector: ".threads-row-title" })).toBeTruthy();
  await waitFor(() => expect(screen.queryByText("Thread prefix1")).toBeNull());
  expect(screen.queryByRole("button", { name: "Retry thread list" })).toBeNull();
  expect(scans).toBe(3);
});
