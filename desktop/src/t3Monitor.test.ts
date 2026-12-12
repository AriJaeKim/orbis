// @vitest-environment jsdom
import { beforeAll, beforeEach, expect, it, vi } from "vitest";

let html: string;
let setup: Function;
beforeAll(async () => {
  const fsMod = "node:fs";
  const fs = await import(/* @vite-ignore */ fsMod);
  html = fs.readFileSync("../web/index.html", "utf8");
  setup = new Function("document", "fetch",
    html.slice(html.indexOf("const T3_ROOT ="), html.indexOf("  t3Monitor();")) +
    "return t3Monitor;");
});

const request = vi.fn();
beforeEach(() => {
  request.mockReset();
  document.body.innerHTML = html.slice(html.indexOf('<div class="panel dfh-panel"'), html.indexOf("<!-- Maximize Usage Mode omitted"));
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
