// @vitest-environment jsdom
import { afterEach, beforeAll, expect, it, vi } from "vitest";
import { html as dashboardHtml } from "./webDashboardFixture";

let html: string;
let page: Document;
let readWebFile: (relPath: string) => string;
beforeAll(async () => {
  const moduleName = "node:fs";
  const fs = await import(/* @vite-ignore */ moduleName);
  readWebFile = (relPath: string) => fs.readFileSync(`../web/${relPath.replace(/^\/+/, "")}`, "utf8");
  html = dashboardHtml;
  page = new DOMParser().parseFromString(html, "text/html");
});

afterEach(() => {
  vi.useRealTimers();
  document.body.replaceChildren();
});

function between(start: string, end: string) {
  const first = html.indexOf(start);
  const last = html.indexOf(end, first);
  if (first < 0 || last < 0) throw new Error("Missing dashboard section " + start);
  return html.slice(first, last);
}

const byId = (id: string) => document.getElementById(id)!;
const response = (data: unknown) => ({ ok: true, json: async () => data });

function mountCoach() {
  document.body.append(page.getElementById("fwFleetCoachPanel")!.cloneNode(true));
  const fetch = vi.fn();
  const initial = vi.fn();
  new Function("fwPanelRead", "window", "setTimeout", "setInterval", "fwVisibleInterval", "fwStopInterval",
    between("(function initFleetCoachLoopCard()", "(function initUsageEffLevers()")
  )(async (url: string) => ({ data: await (await fetch(url)).json() }), {}, initial, vi.fn(), vi.fn(), vi.fn());
  const poll = initial.mock.calls[0][0] as () => Promise<void>;
  return { fetch, poll };
}

const counts = { lessons_available: true, lessons_enabled: true, active_count: 0, approved_count: 0, pending_l2_count: 0 };

it("keeps unknown Coach counts through unavailable snapshots and accepts verified zero", async () => {
  const { fetch, poll } = mountCoach();
  const active = byId("fwCoachLessonsHdr");
  expect(active.textContent).toBe("Active Lessons (—)");
  expect(byId("fwCoachPendingHdr").textContent).toContain("(—)");
  for (const coach_loop of [
    { lessons_available: false, active_count: null, lessons: [], pending_l2: [] },
    { ...counts, approved_count: null },
    { ...counts, lessons_available: false },
  ]) {
    fetch.mockResolvedValueOnce(response({ coach_loop }));
    await poll();
    expect(active.textContent).toBe("Active Lessons (—)");
  }
  fetch.mockResolvedValueOnce(response({ coach_loop: counts }));
  await poll();
  expect(active.textContent).toBe("Active Lessons (0)");
  expect(byId("fwCoachPendingHdr").textContent).toContain("(0)");
});

it("retains verified L3 and L2 totals on disconnect until Coach recovers", async () => {
  const { fetch, poll } = mountCoach();
  fetch.mockResolvedValueOnce(response({ coach_loop: { ...counts, active_count: 3, approved_count: 2, pending_l2_count: 1 } }))
    .mockRejectedValueOnce(new Error("offline"))
    .mockResolvedValueOnce({ ok: false })
    .mockResolvedValueOnce(response({}))
    .mockResolvedValueOnce(response({ coach_loop: counts }));
  await poll();
  for (let i = 0; i < 3; i++) {
    await poll();
    expect(byId("fwCoachLessonsHdr").textContent).toContain("5 live");
    expect(byId("fwCoachPendingHdr").textContent).toContain("(1)");
    expect(byId("fwFleetCoachPanel").textContent).toContain("Stale / Reconnecting");
  }
  await poll();
  expect(byId("fwCoachLessonsHdr").textContent).toBe("Active Lessons (0)");
  expect(byId("fwFleetCoachPanel").textContent).not.toContain("Stale");
});

it("expands all six devices in one tap and preserves expansion on live updates", () => {
  document.body.append(page.getElementById("dfhDevicesList")!.closest(".dfh-col")!.cloneNode(true));
  const render = new Function("$", "escapeHtml",
    between("const STALE_PR_WINDOW_MS", "function buildCompanionLocalReply") +
    between("function fwNormalizeWorktrees(", "function saveInbox(") +
    between("let activeTipTrigger", "function syncPlainEnglishLabels") + "return renderDefaultFleetHubLive;"
  )(byId, String);
  const nodes = Array.from({ length: 6 }, (_, i) => ({ host: "peer-" + i, online: true }));
  const rows = () => document.querySelectorAll(".dfh-item-title");
  render({ fleet: { nodes } });
  expect(byId("dfhDevicesCountTag").textContent).toBe("6 online");
  expect(rows()).toHaveLength(4);
  const toggle = document.querySelector("button")!;
  expect(toggle.textContent).toBe("Show all 6 devices");
  toggle.click();
  expect(Array.from(rows(), row => row.textContent)).toEqual(nodes.map(node => node.host));
  expect(toggle.getAttribute("aria-expanded")).toBe("true");
  render({ fleet: { nodes } });
  expect(rows()).toHaveLength(6);
  toggle.click();
  expect(rows()).toHaveLength(4);
  render({ fleet: { nodes: nodes.slice(0, 4) } });
  expect(toggle.hidden).toBe(true);
});

function mountRag() {
  const fetch = vi.fn();
  const host = document.body.appendChild(document.createElement("div"));
  const api = new Function("fetch", "window",
    page.getElementById("fwRagVisualScript")!.textContent + "\nreturn window.FW_RAG_VISUAL;"
  )(fetch, {});
  api.mountFleet(host);
  return { fetch, refresh: host.querySelector("button")!, status: () => host.querySelector('[role="status"]')!.textContent };
}

it("reports a RAG status check and labels cached results when the next refresh fails", async () => {
  const { fetch, refresh, status } = mountRag();
  fetch.mockResolvedValueOnce(response({ available: true, total_files: 17 }))
    .mockResolvedValueOnce({ ok: false, status: 503 });
  refresh.click();
  expect(refresh.disabled).toBe(true);
  expect(refresh.textContent).toBe("Refreshing…");
  await vi.waitFor(() => expect(refresh.disabled).toBe(false));
  expect(status()).toMatch(/Status refreshed.*Last checked.*\d/i);
  refresh.click();
  await vi.waitFor(() => expect(refresh.disabled).toBe(false));
  expect(status()).toMatch(/failed.*cached.*Last checked.*\d/i);
  expect(document.querySelector(".frc-badge")!.textContent).toBe("Cached");
  expect(document.querySelector(".frc-kpis")!.textContent).toContain("17");
  expect(refresh.textContent).toBe("Refresh");
});

it("aborts a stalled RAG request and enables retry", async () => {
  vi.useFakeTimers();
  const { fetch, refresh, status } = mountRag();
  fetch.mockImplementation((_url, { signal }) => new Promise((_resolve, reject) => {
    signal.addEventListener("abort", () => reject(signal.reason));
  }));
  refresh.click();
  await vi.advanceTimersByTimeAsync(15000);
  expect(refresh.disabled).toBe(false);
  expect(status()).toMatch(/timed out.*Last checked.*\d/i);
});

it("distinguishes unavailable and malformed RAG responses from a successful refresh", async () => {
  const { fetch, refresh, status } = mountRag();
  fetch.mockResolvedValueOnce(response({ available: false })).mockResolvedValueOnce(response({}));
  refresh.click();
  await vi.waitFor(() => expect(refresh.disabled).toBe(false));
  expect(status()).toMatch(/Index unavailable.*Last checked/);
  refresh.click();
  await vi.waitFor(() => expect(refresh.disabled).toBe(false));
  expect(status()).toMatch(/failed.*Last checked/);
});

it("keeps the Agents controls from shrinking into the filter row", () => {
  const cssNode = page.getElementById("fwThreadInspectorCss")!;
  if (cssNode.tagName === "LINK") {
    const style = document.createElement("style");
    style.textContent = readWebFile(cssNode.getAttribute("href")!);
    document.body.append(style);
  } else {
    document.body.append(cssNode.cloneNode(true));
  }
  document.body.append(page.getElementById("fwThreadInspectorDialog")!.cloneNode(true));
  const header = byId("fwTiRefreshBtn").closest("header")!;
  for (const row of [header, byId("fwTiFilterBar"), byId("fwTiRagBar")]) {
    expect(getComputedStyle(row).flexShrink).toBe("0");
    expect(getComputedStyle(row).flexWrap).toBe("wrap");
  }
});
