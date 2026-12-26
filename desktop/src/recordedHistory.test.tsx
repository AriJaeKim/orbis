// @vitest-environment jsdom
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { App } from "./App";
import { readWorkspaceSummaries } from "./workspaceSnapshots";
import { DEMO_PROVIDERS_PACING } from "./demo";

const invoke = vi.hoisted(() => vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>());
vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke }));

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
      case "daemon_poll_events": return new Promise(() => {});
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
  fireEvent.click(await screen.findByRole("button", { name: /Prompter/i }));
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
  fireEvent.click(await screen.findByRole("button", { name: /Prompter/i }));
  await screen.findByText("History 49", {}, { timeout: 4000 });
  const draft = screen.getByLabelText("Prompt");
  fireEvent.change(draft, { target: { value: "Run once" } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  const refresh = await screen.findByRole("button", { name: "Refresh thread history" });
  expect(screen.getByText("Prompt accepted.")).toBeTruthy();
  expect(screen.getByText("History 49")).toBeTruthy();
  expect(draft).toHaveProperty("value", "");
  expect(screen.queryByRole("button", { name: "Restore draft" })).toBeNull();
  expect(Object.keys(sessionStorage).filter(key => key.startsWith("orbis.pendingTurn."))).toEqual([]);
  fireEvent.change(draft, { target: { value: "Next draft" } });
  fireEvent.click(refresh);
  expect(await screen.findByText("History 51")).toBeTruthy();
  expect(draft).toHaveProperty("value", "Next draft");
  expect(screen.queryByRole("button", { name: "Refresh thread history" })).toBeNull();
  expect(reads).toEqual([null, null, null]);
  expect(invoke.mock.calls.filter(([cmd]) => cmd === "daemon_web_prompt")).toHaveLength(1);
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
  render(<App />);
  fireEvent.click(await screen.findByRole("button", { name: /Threads/i }));
  const retry = await screen.findByRole("button", { name: "Retry thread list" });
  expect(await screen.findByText("Thread prefix1")).toBeTruthy();
  expect(screen.getByText("Thread prefix2")).toBeTruthy();
  expect(scans).toBe(2);
  fireEvent.click(retry);
  expect(await screen.findByText("Thread done")).toBeTruthy();
  await waitFor(() => expect(screen.queryByText("Thread prefix1")).toBeNull());
  expect(screen.queryByRole("button", { name: "Retry thread list" })).toBeNull();
  expect(scans).toBe(3);
});
