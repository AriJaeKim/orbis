// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const tauri = vi.hoisted(() => ({
  isTauri: vi.fn<() => boolean>(() => true),
  invoke: vi.fn<(cmd: string, args?: Record<string, unknown>) => Promise<unknown>>(),
}));
vi.mock("@tauri-apps/api/core", () => tauri);

import { App } from "./App";
import { INITIAL_DAEMON_WORKSPACE, applyThreadChange } from "./prompterShell";
import { MODE_STORAGE_KEY } from "./shellState";
import * as feeds from "./panelWorkbench/panelFeeds";
import type { DaemonThreadRecord } from "./daemonApi";

const record = (effort?: string): DaemonThreadRecord => ({
  id: "thr-1", title: "Effort thread", provider: "codex", model: "gpt-6.3-astra", effort,
  created_at: "2026-12-07T18:00:00Z", updated_at: "2026-12-07T18:01:00Z", messages: [],
});

beforeEach(() => {
  localStorage.setItem("fw_desktop_onboarding_v1", JSON.stringify({ completed: true, skipped: false, mode: "pro" }));
  localStorage.setItem(MODE_STORAGE_KEY, "pro");
  vi.spyOn(feeds, "apiJson").mockResolvedValue({ providers: [{ provider: "codex", models: [
    { id: "gpt-6.3-astra", supported_effort_levels: ["low", "medium", "high", "ultra"] },
  ] }] });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); localStorage.clear(); });

/** Sends while the level is still being saved. React renders nothing between the reply and the send. */
async function sendAfterPicking(saved: string | undefined, level: string) {
  let thread = record(saved);
  const sent: Record<string, unknown>[] = [];
  let reply!: () => void;
  const replied = new Promise<void>(resolve => { reply = resolve; });
  tauri.invoke.mockImplementation(async (cmd, args) => {
    switch (cmd) {
      case "get_daemon_live_view": return { source: "live", fallback_reason: null, pacing: null, providers: null, snapshot: null,
        status: { pid: 1, interval_s: 60, updated_at: new Date().toISOString(), snapshot_at: new Date().toISOString(),
          level: "OK", weekly_pct: 25, weekly_elapsed_pct: 30, session_pct: 15, meters: {} } };
      case "daemon_list_thread_summaries": {
        const { messages, ...row } = thread;
        return { schema_version: 1, has_more: false, next_cursor: null, threads: [{ ...row, message_count: messages.length }] };
      }
      case "daemon_list_delegates": return [];
      case "daemon_get_thread_page": return { thread, older_cursor: null, has_more: false };
      // The provider's own default. It must never replace the thread's choice.
      case "daemon_get_toggles": return { toggles: { provider_granularity: { codex: { effort: "medium" } } } };
      case "daemon_poll_events": return new Promise(() => undefined);
      case "daemon_change_thread": {
        const { effort } = (args?.change as { patch: { effort: string | null } }).patch;
        await replied;
        thread = record(effort ?? undefined);
        return { id: thread.id, title: thread.title, pinned: false, starred: false, archived: false, effort };
      }
      case "daemon_web_prompt": sent.push(args?.payload as Record<string, unknown>); return { ok: true };
      default: return null;
    }
  });
  render(<App initialView="chats" />);
  fireEvent.click(await screen.findByRole("button", { name: /Threads/i }));
  fireEvent.click(await screen.findByText("Effort thread", { selector: ".threads-row-title" }));
  const select = await screen.findByLabelText("Thread effort") as HTMLSelectElement;
  await waitFor(() => expect([...select.options].map(option => option.value)).toContain("ultra"));
  await waitFor(() => expect(select.value).toBe(saved ?? ""));
  fireEvent.change(select, { target: { value: level } });
  fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: "Go" } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
  expect(sent).toHaveLength(0);
  // act() holds every render until its callback ends.
  await act(async () => {
    reply();
    for (let i = 0; i < 200 && !sent.length; i++) await new Promise(resolve => setTimeout(resolve, 5));
  });
  expect(sent).toHaveLength(1);
  return sent[0].effort;
}

it("leaves a level just saved to the daemon instead of sending the provider default", async () => {
  expect(await sendAfterPicking(undefined, "ultra")).toBeUndefined();
});

it("uses the provider default right after the saved level is cleared", async () => {
  expect(await sendAfterPicking("high", "")).toBe("medium");
});

it("applies a confirmed thread change to the state it is given", () => {
  const state = { ...INITIAL_DAEMON_WORKSPACE, threads: { "thr-1": record("high") }, selectedThreadId: "thr-1" };
  const shown = { id: "thr-1", title: "Effort thread", pinned: false, starred: false, archived: false };
  expect(applyThreadChange(state, "thr-1", { ...shown, effort: undefined }).threads["thr-1"].effort).toBeUndefined();
  expect(applyThreadChange(state, "thr-1", { ...shown, archived: true }).selectedThreadId).not.toBe("thr-1");
  expect(applyThreadChange(state, "thr-1", null).threads).toEqual({});
  expect(applyThreadChange(state, "gone", { ...shown, id: "gone" }).threads).toEqual(state.threads);
  expect(state.threads["thr-1"].effort).toBe("high");
});
