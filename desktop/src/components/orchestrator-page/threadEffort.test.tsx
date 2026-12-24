// @vitest-environment jsdom
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, expect, it, vi } from "vitest";
import { changeDaemonThread } from "../../daemonThreads";
import { parseSummaryPage } from "../../daemonThreadSummaries";
import { V1_ROUTES } from "../../generated/v1-client";
import { INITIAL_DAEMON_WORKSPACE, reconcileThreadsSnapshot } from "../../prompterShell";
import * as feeds from "../../panelWorkbench/panelFeeds";
import { OrchestratorPage } from "./OrchestratorPage";
import { loadEffortCatalog } from "./useThreadEffort";

const THREADS = {
  a: { id: "a", provider: "codex", model: "gpt", effort: "low" as string | undefined },
  b: { id: "b", provider: "codex", model: "gpt", effort: "high" as string | undefined },
  c: { id: "c", provider: "claude", model: "small", effort: undefined as string | undefined },
};
type Id = keyof typeof THREADS;
type Save = (id: string, effort: string | null) => Promise<void>;

let open: (id: Id) => void;
const effort = () => screen.getByLabelText("Thread effort") as HTMLSelectElement;
const options = () => [...effort().options].map(option => option.value);
const pick = (value: string) => fireEvent.change(effort(), { target: { value } });
const send = (text: string) => {
  fireEvent.change(screen.getByLabelText("Prompt"), { target: { value: text } });
  fireEvent.click(screen.getByRole("button", { name: "Send" }));
};

// Mirrors App: a confirmed save updates the thread record, a failed one leaves it alone.
function Host({ save, onSend }: { save: Save; onSend?: () => Promise<{ accepted: boolean }> }) {
  const [threads, setThreads] = useState(THREADS);
  const [id, setId] = useState<Id>("a");
  open = setId;
  return <OrchestratorPage state={{ status: "running", model: "auto" }} entries={[]} routeThread={threads[id]}
    onSendPrompt={onSend ?? (async () => ({ accepted: true }))}
    onSaveEffort={async (target, level) => {
      await save(target, level);
      setThreads(prev => ({ ...prev, [target]: { ...prev[target as Id], effort: level ?? undefined } }));
    }} />;
}

beforeEach(() => {
  vi.spyOn(feeds, "apiJson").mockResolvedValue({ providers: [
    { provider: "codex", models: [{ id: "gpt", supported_effort_levels: ["low", "medium", "high", "max"] }] },
    { provider: "claudeAgent", models: [{ id: "small", supported_effort_levels: ["low"] }] },
  ] });
});
afterEach(() => { cleanup(); vi.restoreAllMocks(); vi.unstubAllGlobals(); });

it("shows each thread's own level and the levels its model supports", async () => {
  const save = vi.fn<Save>();
  render(<Host save={save} />);
  expect(effort().value).toBe("low");
  await waitFor(() => expect(options()).toEqual(["", "low", "medium", "high", "max"]));
  expect(feeds.apiJson).toHaveBeenCalledWith("GET", V1_ROUTES.getModelsCatalog);
  act(() => open("b"));
  expect(effort().value).toBe("high");
  act(() => open("c"));
  expect(effort().value).toBe("");
  expect(options()).toEqual(["", "low"]);
  act(() => open("a"));
  expect(effort().value).toBe("low");
  expect(save).not.toHaveBeenCalled();
});

it("keeps the common levels when the catalog is unavailable", async () => {
  vi.mocked(feeds.apiJson).mockRejectedValue(new Error("offline"));
  await act(async () => { render(<Host save={vi.fn<Save>()} />); });
  expect(options()).toEqual(["", "low", "medium", "high", "xhigh"]);
});

it("saves to the open thread only, and Default clears it", async () => {
  const save = vi.fn<Save>().mockResolvedValue();
  render(<Host save={save} />);
  await act(async () => pick("medium"));
  expect(save).toHaveBeenLastCalledWith("a", "medium");
  act(() => open("b"));
  expect(effort().value).toBe("high");
  act(() => open("a"));
  expect(effort().value).toBe("medium");
  await act(async () => pick(""));
  expect(save).toHaveBeenLastCalledWith("a", null);
  expect(effort().value).toBe("");
});

it("restores the saved level and reports a failed save on its own thread", async () => {
  let reject!: (error: Error) => void;
  render(<Host save={() => new Promise((_, fail) => { reject = fail; })} />);
  pick("high");
  expect(effort().value).toBe("high");
  act(() => open("b"));
  await act(async () => reject(new Error("Daemon offline.")));
  expect(effort().value).toBe("high");
  expect(screen.queryByText(/Could not save effort/)).toBeNull();
  act(() => open("a"));
  expect(effort().value).toBe("low");
  expect(screen.getByText("Could not save effort. Daemon offline.")).toBeTruthy();
});

it("saves quick changes in order and holds a prompt until the last one", async () => {
  const replies: (() => void)[] = [];
  const save = vi.fn<Save>(() => new Promise(resolve => { replies.push(resolve); }));
  const onSend = vi.fn().mockResolvedValue({ accepted: true });
  render(<Host save={save} onSend={onSend} />);
  await waitFor(() => expect(options()).toContain("max"));
  pick("medium");
  pick("high");
  pick("max");
  send("review");
  expect(onSend).not.toHaveBeenCalled();
  await act(async () => replies[0]());
  await act(async () => replies[1]());
  expect(save.mock.calls).toEqual([["a", "medium"], ["a", "max"]]);
  expect(effort().value).toBe("max");
  expect(onSend).toHaveBeenCalledWith(expect.objectContaining({ text: "review", effort: "max" }));
});

it("never sends a level whose save failed", async () => {
  let reject!: (error: Error) => void;
  const onSend = vi.fn().mockResolvedValue({ accepted: true });
  render(<Host save={() => new Promise((_, fail) => { reject = fail; })} onSend={onSend} />);
  await waitFor(() => expect(options()).toContain("max"));
  pick("max");
  send("review");
  expect(onSend).not.toHaveBeenCalled();
  await act(async () => reject(new Error("Daemon offline.")));
  expect(onSend).toHaveBeenCalledTimes(1);
  expect(onSend.mock.calls[0][0]).toMatchObject({ text: "review" });
  expect(onSend.mock.calls[0][0]).not.toHaveProperty("effort");
});

it("drops the failed level from a prompt queued behind a turn that outlasts the save", async () => {
  let reject!: (error: Error) => void;
  let finish!: (result: { accepted: boolean }) => void;
  const onSend = vi.fn().mockResolvedValue({ accepted: true })
    .mockImplementationOnce(() => new Promise(resolve => { finish = resolve; }));
  render(<Host save={() => new Promise((_, fail) => { reject = fail; })} onSend={onSend} />);
  await waitFor(() => expect(options()).toContain("max"));
  send("first");
  await waitFor(() => expect(onSend).toHaveBeenCalledTimes(1));
  pick("max");
  send("second\nline");
  await act(async () => reject(new Error("Daemon offline.")));
  send("third\nline");
  expect(onSend).toHaveBeenCalledTimes(1);
  await act(async () => finish({ accepted: true }));
  await waitFor(() => expect(onSend).toHaveBeenCalledTimes(3));
  expect(onSend.mock.calls[1][0]).toMatchObject({ text: "second\nline" });
  expect(onSend.mock.calls[1][0]).not.toHaveProperty("effort");
  expect(onSend.mock.calls[2][0]).toMatchObject({ text: "third\nline", effort: "low" });
});

it("offers only levels the daemon saves, in lower case", async () => {
  vi.mocked(feeds.apiJson).mockResolvedValue({ providers: [
    { provider: "codex", models: [
      { id: "gpt-6.3-astra", supported_effort_levels: ["auto", "none", "minimal", "Low", "HIGH", "high", "Ultra", "persistent", 3] },
      { id: "gpt-6-luna", supported_effort_levels: ["low", "ultra", "persistent"] },
    ] },
    { provider: "claudeAgent", models: [{ id: "claude-opus-5-5", supported_effort_levels: ["max", "ultrathink", "ultra"] }] },
  ] });
  expect(await loadEffortCatalog()).toEqual({
    codex: { "gpt-6.3-astra": ["low", "high", "ultra", "persistent"], "gpt-6-luna": ["low"] },
    claudeAgent: { "claude-opus-5-5": ["max", "ultrathink"] },
  });
});

it("patches the thread and rejects a reply that does not confirm the level", async () => {
  const thread = { id: "a", title: "A", pinned: false, starred: false, archived: false };
  const reply = (extra: object) => new Response(JSON.stringify({ schema_version: 1, thread: { ...thread, ...extra } }),
    { headers: { "Content-Type": "application/json" } });
  const fetch = vi.fn().mockResolvedValueOnce(reply({ effort: "high" })).mockResolvedValueOnce(reply({ effort: null }))
    .mockResolvedValueOnce(reply({})).mockResolvedValueOnce(reply({}));
  vi.stubGlobal("fetch", fetch);
  const change = (level: string | null) => changeDaemonThread("a", { type: "update", patch: { effort: level } });
  expect(await change("high")).toEqual({ ...thread, effort: "high" });
  expect(fetch.mock.calls[0][0]).toBe(V1_ROUTES.patchThreadsId.replace("{id}", "a"));
  expect(fetch.mock.calls[0][1]).toMatchObject({ method: "PATCH", body: JSON.stringify({ effort: "high" }) });
  const cleared = await change(null);
  expect(cleared).toHaveProperty("effort", undefined);
  expect(JSON.parse(fetch.mock.calls[1][1].body)).toEqual({ effort: null });
  // A reply may omit a cleared level. The cached one still goes.
  expect(await change(null)).toHaveProperty("effort", undefined);
  await expect(change("low")).rejects.toThrow("invalid thread update");
});

it("reads the level from thread summaries and drops one cleared elsewhere", () => {
  const row = { id: "a", title: "A", provider: "codex", model: "gpt", created_at: "t", updated_at: "t", message_count: 0 };
  const page = (extra: object) => parseSummaryPage({ schema_version: 1, threads: [{ ...row, ...extra }],
    next_cursor: null, has_more: false }, undefined, () => true).threads as never;
  const saved = reconcileThreadsSnapshot(INITIAL_DAEMON_WORKSPACE, page({ effort: "high" }));
  expect(saved.threads.a.effort).toBe("high");
  expect(reconcileThreadsSnapshot(saved, page({})).threads.a.effort).toBeUndefined();
  expect(() => page({ effort: 3 })).toThrow();
});
