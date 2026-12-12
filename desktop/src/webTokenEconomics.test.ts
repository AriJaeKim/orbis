// @vitest-environment jsdom
import { afterEach, beforeEach, expect, it, vi } from "vitest";

const fsMod = "node:fs";
const fs = await import(/* @vite-ignore */ fsMod);
const html = fs.readFileSync("../web/index.html", "utf8") as string;
const card = html.match(/<section [^>]*id="tokenEconomicsDetails"[\s\S]*?<\/section>/)![0];
const code = html.slice(html.indexOf("  function initTokenEconomics()"), html.indexOf("  function toast(", html.indexOf("  function initTokenEconomics()")));
const init = new Function("serverToggles", code + "\ninitTokenEconomics();");
const key = "token_cache_economics_enabled";
const request = vi.fn();
const toggle = () => document.querySelector<HTMLInputElement>("#tokEconEnabled")!;
const refresh = () => document.querySelector<HTMLButtonElement>("#tokEconRefresh")!;
const values = () => Array.from(document.querySelectorAll(".tok-kpi-val"), el => el.textContent);
const response = (data: unknown) => ({ ok: true, json: async () => data });
const saved = (enabled: boolean) => response({ toggles: { [key]: enabled } });

beforeEach(() => {
  document.body.innerHTML = card;
  localStorage.clear();
  vi.stubGlobal("fetch", request.mockReset());
});
afterEach(() => {
  vi.unstubAllGlobals();
  vi.useRealTimers();
});

it("starts off without requesting settings or polling telemetry", async () => {
  vi.useFakeTimers();
  const settings = vi.fn();
  init(settings);
  await vi.advanceTimersByTimeAsync(60000);
  expect(settings).not.toHaveBeenCalled();
  expect(request).not.toHaveBeenCalled();
  expect(toggle().checked).toBe(false);
  expect(refresh().hidden).toBe(true);
  expect(values()).toEqual([]);
});

it("saves consent, reads the flat daemon response and clears on opt-out", async () => {
  init();
  request.mockResolvedValueOnce(saved(true)).mockResolvedValueOnce(response({
    available: true, processed_tokens: 110, cached_input_tokens: 75,
    uncached_input_tokens: 25, output_tokens: 10, cache_hit_pct: 75,
    total_cost_usd: 1.2, cache_savings_usd: 0.45, cost_complete: true
  })).mockResolvedValueOnce(saved(false));
  toggle().click();
  await vi.waitFor(() => expect(values()).toEqual(["110", "75", "25", "10", "75%", "$1.20", "$0.45"]));
  expect(request).toHaveBeenNthCalledWith(1, "/api/toggles", expect.objectContaining({
    method: "PATCH", body: JSON.stringify({ [key]: true })
  }));
  expect(request).toHaveBeenNthCalledWith(2, "/v1/token-economics", expect.objectContaining({ credentials: "same-origin" }));
  expect(localStorage.getItem(key)).toBe("true");
  toggle().click();
  expect(values()).toEqual([]);
  expect(refresh().hidden).toBe(true);
  expect(localStorage.getItem(key)).toBe("false");
  await vi.waitFor(() => expect(toggle().disabled).toBe(false));
  expect(JSON.parse(request.mock.calls[2][1].body)).toEqual({ [key]: false });
});

it("requires daemon confirmation before restoring browser consent", async () => {
  localStorage.setItem(key, "true");
  init(async () => ({ [key]: false }));
  await vi.waitFor(() => expect(toggle().disabled).toBe(false));
  expect(request).not.toHaveBeenCalled();
  expect(toggle().checked).toBe(false);
});

it("keeps measured zero distinct from unknown and retries unavailable telemetry", async () => {
  localStorage.setItem(key, "true");
  request.mockResolvedValueOnce(response({ available: false })).mockResolvedValueOnce(response({
    available: true, cached_input_tokens: 0, cache_hit_pct: null, cost_complete: false, total_cost_usd: 0
  }));
  init(async () => ({ [key]: true }));
  await vi.waitFor(() => expect(document.body.textContent).toContain("Telemetry unavailable"));
  expect(document.getElementById("tokEconStatus")!.textContent).toContain("no readable summary");
  expect(values()).toEqual([]);
  refresh().click();
  await vi.waitFor(() => expect(values()).toEqual(["—", "0", "—", "—", "—", "—", "—"]));
});

it("aborts outstanding reads and ignores late responses", async () => {
  let resolve!: (v: unknown) => void;
  request.mockResolvedValueOnce(saved(true)).mockImplementationOnce(() => new Promise(r => { resolve = r; }))
    .mockResolvedValueOnce(saved(false));
  init();
  toggle().click();
  await vi.waitFor(() => expect(request).toHaveBeenCalledTimes(2));
  toggle().click();
  expect(request.mock.calls[1][1].signal.aborted).toBe(true);
  resolve(response({ available: true, processed_tokens: 999 }));
  await vi.waitFor(() => expect(toggle().disabled).toBe(false));
  expect(values()).toEqual([]);
});

it("fails closed if the daemon rejects the preference", async () => {
  request.mockResolvedValueOnce({ ok: false });
  init();
  toggle().click();
  await vi.waitFor(() => expect(document.body.textContent).toContain("Could not save"));
  expect(toggle().checked).toBe(false);
  expect(request).toHaveBeenCalledTimes(1);
});
