// @vitest-environment jsdom
import { beforeAll, beforeEach, expect, it, vi } from "vitest";

let html: string;
let setup: Function;
beforeAll(async () => {
  const fsMod = "node:fs";
  const fs = await import(/* @vite-ignore */ fsMod);
  html = fs.readFileSync("../web/index.html", "utf8");
  setup = new Function("document", "fetch",
    html.slice(html.indexOf("function isRunningStatus(st)"), html.indexOf("function isCompletedStatus(st)")) +
    html.slice(html.indexOf("const T3_ROOT ="), html.indexOf("  t3Monitor();")) +
    "return t3Monitor;");
});

const request = vi.fn();
beforeEach(() => {
  request.mockReset();
  localStorage.clear();
  document.body.innerHTML = html.slice(html.indexOf('<div class="panel dfh-panel"'), html.indexOf("<!-- Maximize Usage Mode omitted")) +
    html.slice(html.indexOf('<div class="setting-group" id="t3DisplaySettings"'), html.indexOf("<!-- Component Design Style"));
});
const reply = (data: unknown) => ({ ok: true, json: async () => data });
const read = (id: string) => document.getElementById(id)!.textContent!;

it("places a single monitor in the hub and renders active work as text", async () => {
  expect(html.match(/id="t3Bridge"/g)).toHaveLength(1);
  expect(document.querySelector("#defaultFleetHubPanel .dfh-grid > #dfhT3 #t3Bridge")).toBeTruthy();
  const title = "<img src=x onerror=alert(1)>";
  request.mockResolvedValueOnce(reply({ bridge: { up: true, latency_ms: 0 },
    t3_projects: [{ title }], t3_leases: [{ thread_id: "older" }] }))
    .mockResolvedValueOnce(reply({ threads: [
      { id: "a", title, status: "running" }, { id: "b", subagents_count: 2 },
      { id: "idle", subagents_count: 0 }], next_offset: 25 }));
  await setup(document, request)();
  expect(request.mock.calls.map(c => c[0])).toEqual(["/v1/integrations/t3", "/v1/integrations/t3/threads?offset=0"]);
  expect(read("t3Bridge")).toContain("Online");
  expect(read("t3ProjectList")).toBe(title);
  expect(read("t3Activity")).toContain(title);
  expect(read("t3Activity")).toContain("2 subagents");
  expect(read("t3Activity")).toContain("older");
  expect(read("t3Activity")).not.toContain("idle");
  expect(document.querySelector("#dfhT3 img")).toBeNull();
});

it("distinguishes offline and empty from missing evidence on refresh", async () => {
  request.mockResolvedValueOnce(reply({ bridge: { up: false }, t3_projects: [], t3_leases: [] }))
    .mockResolvedValueOnce(reply({ threads: [] }));
  const refresh = setup(document, request);
  await refresh();
  expect(read("t3Bridge")).toContain("Offline");
  expect(read("t3Activity")).toContain("No active");
  expect(read("t3ProjectList")).toBe("No projects");
  request.mockResolvedValueOnce(reply({ bridge: {} })).mockRejectedValueOnce(Error());
  document.getElementById("t3Refresh")!.click();
  await refresh();
  expect(read("t3Bridge")).toBe("Bridge Unknown");
  expect(read("t3Activity")).toContain("subagents unknown");
  expect(read("t3ProjectList")).toBe("Unknown");
  expect(request).toHaveBeenCalledTimes(4);
});

function mountViews() {
  const list = document.createElement("div");
  const stream = document.createElement("div");
  const open = vi.fn();
  const section = (start: string, end: string) => html.slice(html.indexOf(start), html.indexOf(end, html.indexOf(start)));
  const refresh = new Function("fetch", "listEl", "orchStream", "t3Open", "loadThread", `
    const activeFilter = "running", searchInput = { value: "" }, isDockedOrch = true, activeThreadId = null;
    const collectRunningItems = () => [], allDelegates = [], allSchedules = [];
    const updateFloatingPill = () => renderMainConsoleLiveFeed();
    ${section("function esc(s) {", "\n  }")}
    }
    ${section("function isRunningStatus(st)", "function isCompletedStatus(st)")}
    ${section("function isScheduledThreadRecord(t)", "const SCHEDULED_SORT_STORAGE_KEY")}
    ${section("const T3_ROOT =", "  t3Monitor();")}
    ${section("function t3Button(", "function t3Render()")}
    ${section("function parseScheduledTimestampMs(", "function firstScheduledTimestampMs(")}
    ${section("function formatTimestamp(raw)", "function sanitizeRelativePath(")}
    ${section("function collectOrchestratorOutputItems()", 'window.addEventListener("fw:orch-prompt-finished"')}
    return t3Monitor;
  `)(request, list, stream, open, (tid: string, _b: unknown, thread: unknown) => open(thread || { id: tid }));
  return { list, stream, open, refresh };
}

it("keeps display choices independent and restores them across reloads", async () => {
  const thread = { id: "a", title: "Build", model: "Model A", status: "working", preview: "<img>reply" };
  request.mockImplementation(async url => reply(url.endsWith("/t3")
    ? { t3_leases: [] } : { threads: [thread, { id: "b", status: "idle" }] }));
  const { list, stream, open, refresh } = mountViews();
  await refresh();
  // Both views default on. Either can be disabled independently.
  expect(list.children).toHaveLength(1);
  expect(stream.textContent).toContain("Running now (1)");
  expect(stream.querySelectorAll("article")).toHaveLength(1);
  document.getElementById("t3Console")!.click();
  expect(stream.querySelectorAll("article")).toHaveLength(0);
  expect(list.children).toHaveLength(1);
  document.getElementById("t3Running")!.click();
  expect(list.children).toHaveLength(0);
  expect(stream.children).toHaveLength(0);
  document.getElementById("t3Console")!.click();
  expect(stream.textContent).toContain("T3 · Build");
  expect(stream.textContent).toContain("<img>reply");
  expect(stream.querySelector("img")).toBeNull();
  expect(list.children).toHaveLength(0);
  const output = stream.querySelector("article button") as HTMLButtonElement;
  await refresh();
  expect(stream.querySelector("article button")).toBe(output);
  expect(stream.querySelectorAll("article")).toHaveLength(1);
  output.click();
  document.getElementById("t3Running")!.click();
  expect(list.textContent).toContain("working / Model A");
  expect(list.children).toHaveLength(1);
  list.querySelector("button")!.click();
  expect(open.mock.calls.map(([t]) => t.id)).toEqual(["a", "a"]);
  await refresh();
  document.querySelectorAll<HTMLInputElement>("#t3DisplaySettings input").forEach(input => { input.checked = false; });
  const reloaded = mountViews();
  await reloaded.refresh();
  expect(reloaded.stream.textContent).toContain("T3 · Build");
  expect(reloaded.list.children).toHaveLength(1);
  document.getElementById("t3Console")!.click();
  expect(reloaded.stream.querySelectorAll("article")).toHaveLength(0);
  expect(reloaded.stream.textContent).toContain("Running now (1)");
  expect(reloaded.list.children).toHaveLength(1);
  document.getElementById("t3Running")!.click();
  expect(reloaded.list.children).toHaveLength(0);
  expect(reloaded.stream.children).toHaveLength(0);
});

it("merges leases by thread, updates replies and clears stale activity", async () => {
  localStorage.setItem("fw.t3Console.v1", "1");
  localStorage.setItem("fw.t3Running.v1", "1");
  const { list, stream, refresh } = mountViews();
  request.mockResolvedValueOnce(reply({ t3_leases: [{ thread_id: "a", status: "running" }, { thread_id: "older" }] }))
    .mockResolvedValueOnce(reply({ threads: [{ id: "a", preview: "first" }] }));
  await refresh();
  expect(list.children).toHaveLength(2);
  expect(stream.querySelectorAll("article")).toHaveLength(2);
  expect(list.textContent).toContain("older");
  request.mockResolvedValueOnce(reply({ t3_leases: [] }))
    .mockResolvedValueOnce(reply({ threads: [{ id: "a", status: "completed", preview: "final" }] }));
  await refresh();
  expect(list.children).toHaveLength(0);
  expect(stream.textContent).toContain("completed");
  expect(stream.textContent).toContain("final");
  expect(stream.textContent).not.toContain("first");
  request.mockRejectedValue(Error());
  await refresh();
  expect(stream.children).toHaveLength(0);
});

it("surfaces all recent intermediate and final assistant outputs for a T3 thread in Main Console", async () => {
  localStorage.setItem("fw.t3Console.v1", "1");
  localStorage.setItem("fw.t3Running.v1", "1");
  const { stream, open, refresh } = mountViews();
  request.mockResolvedValueOnce(reply({ t3_leases: [{ thread_id: "orch", status: "running" }] }))
    .mockResolvedValueOnce(reply({
      threads: [{
        id: "orch",
        title: "Main Orchestrator",
        model: "4 Neon",
        status: "running",
        preview: "Restored",
        recent_outputs: [
          { id: "m3", text: "Restored from checkpoint", created_at: "2026-12-14T21:56:37Z", streaming: 0 },
          { id: "m2", text: "Saved checkpoint", created_at: "2026-12-14T21:55:47Z", streaming: 0 },
          { id: "m1", text: "file-size-gate passed", created_at: "2026-12-14T21:54:40Z", streaming: 0 },
        ],
      }],
    }));
  await refresh();
  const cards = stream.querySelectorAll("article.orch-feed-output");
  expect(cards).toHaveLength(3);
  expect(stream.textContent).toContain("file-size-gate passed");
  expect(stream.textContent).toContain("Saved checkpoint");
  expect(stream.textContent).toContain("Restored from checkpoint");
  (cards[1].querySelector("button") as HTMLButtonElement).click();
  expect(open.mock.calls.map(([t]) => t.id)).toEqual(["orch"]);
  expect(cards[0].textContent).toContain("completed");
});

it("stamps each output card with its own local time and never invents one", async () => {
  localStorage.setItem("fw.t3Console.v1", "1");
  const { stream, refresh } = mountViews();
  const local = (iso: string) => new Date(iso).toLocaleString(undefined,
    { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  request.mockResolvedValueOnce(reply({ t3_leases: [] }))
    .mockResolvedValueOnce(reply({
      threads: [{
        id: "orch", title: "Main", model: "4 Neon", updated_at: "2026-12-14T23:00:00Z",
        recent_outputs: [
          { id: "m2", text: "Second", created_at: "2026-12-14T21:56:37Z", streaming: 0 },
          { id: "m1", text: "Undated", streaming: 0 },
        ],
      }],
    }));
  await refresh();
  const metas = [...stream.querySelectorAll("article.orch-feed-output .orch-feed-meta")].map(m => m.textContent);
  // The undated output still sorts by thread time, but shows no borrowed stamp.
  expect(metas).toEqual(["completed · 4 Neon", "completed · 4 Neon · " + local("2026-12-14T21:56:37Z")]);
  expect(stream.textContent).not.toContain(local("2026-12-14T23:00:00Z"));
});

it("does not leak user prompt preview when recent_outputs is an empty array", async () => {
  localStorage.setItem("fw.t3Console.v1", "1");
  const { stream, refresh } = mountViews();
  request.mockResolvedValueOnce(reply({ t3_leases: [{ thread_id: "u1", status: "running" }] }))
    .mockResolvedValueOnce(reply({
      threads: [{
        id: "u1",
        title: "User Prompt Only",
        status: "running",
        preview: "Secret user prompt",
        recent_outputs: [],
      }],
    }));
  await refresh();
  expect(stream.querySelectorAll("article.orch-feed-output")).toHaveLength(0);
  expect(stream.querySelector(".orch-feed-body")).toBeNull();
  expect(stream.textContent).not.toContain("Secret user prompt");
});

it("ignores out-of-range numeric timestamps without aborting render", async () => {
  localStorage.setItem("fw.t3Console.v1", "1");
  const { stream, refresh } = mountViews();
  const local = (iso: string) => new Date(iso).toLocaleString(undefined,
    { month: "short", day: "numeric", hour: "2-digit", minute: "2-digit" });
  request.mockResolvedValueOnce(reply({ t3_leases: [] }))
    .mockResolvedValueOnce(reply({
      threads: [{
        id: "orch", title: "Main", model: "4 Neon", updated_at: "2026-12-14T23:00:00Z",
        recent_outputs: [
          { id: "m-bad", text: "Corrupt timestamp", created_at: 1e18, streaming: 0 },
          { id: "m-ok", text: "Valid timestamp", created_at: "2026-12-14T21:56:37Z", streaming: 0 },
        ],
      }],
    }));
  await refresh();
  const metas = [...stream.querySelectorAll("article.orch-feed-output .orch-feed-meta")].map(m => m.textContent);
  expect(metas).toHaveLength(2);
  expect(metas).toContain("completed · 4 Neon");
  expect(metas).toContain("completed · 4 Neon · " + local("2026-12-14T21:56:37Z"));
});
