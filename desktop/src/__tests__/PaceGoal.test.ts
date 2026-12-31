// @vitest-environment jsdom
import { afterEach, expect, it, vi } from "vitest";
import { V1_ROUTES } from "../generated/v1-client";
import { html as dashboardHtml } from "../webDashboardFixture";
const { readFileSync } = await vi.importActual<{ readFileSync(path: string, encoding: string): string }>("node:fs");
const html = dashboardHtml;

// Vitest serves the desktop root. Supply the matching generated routes to the classic web script.
const paceGoal = readFileSync("../web/assets/pace_goal.js", "utf8")
  .replaceAll('import("./generated/v1-routes.js")', "Promise.resolve(routes)");

const models = ["light", "standard", "complex"].map(tier => ({ tier, provider: "codex", model: tier }));
const cost = { processed_tokens: 1_000_000, total_cost_usd: 4, cost_complete: true };
const prices = models.map(row => ({ ...row, totals: cost }));
const select = () => document.querySelector("select")!;
const lines = () => Array.from(document.querySelectorAll("[data-recommendations] div"), e => e.textContent!);
const refresh = (rows: object[]) => Reflect.get(window, "refreshPaceGoal")(rows);
const choose = (i: number) => {
  select().selectedIndex = i;
  select().dispatchEvent(new Event("change"));
};
async function boot(providers = {}, paid = true, saved = {}, online = true, scores: object[] = []) {
  document.body.innerHTML = html.match(/<form [^>]*id="paceGoal">[\s\S]*?<\/form>/)![0];
  vi.stubGlobal("liveData", { providers });
  vi.stubGlobal("setInterval", vi.fn());
  vi.stubGlobal("fwVisibleInterval", vi.fn());
  vi.stubGlobal("fwStopInterval", vi.fn());
  const request = vi.fn(async (path: string, init: RequestInit) => {
    if (init.method === "POST" && !online) throw Error();
    const payload = path === "/v1/toggles" ? {
      pace_models: models, toggles: init.body ? JSON.parse(String(init.body)) : saved
    } : path.includes("economics") ? { available: paid, by_model: prices }
      : { calibration: { fresh: true, scores } };
    return { ok: true, json: async () => payload };
  });
  vi.stubGlobal("fetch", request);
  new Function("routes", paceGoal)({ V1_ROUTES });
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(request.mock.calls.map(([path]) => path)).toEqual([
    V1_ROUTES.getToggles, V1_ROUTES.getTokenEconomics, V1_ROUTES.getLoopsCatalog,
  ]);
  return request;
}
afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
  Reflect.deleteProperty(window, "refreshPaceGoal");
});
it("persists Optimal via toggles and restores the server selection", async () => {
  const request = await boot();
  choose(3);
  await new Promise(resolve => setTimeout(resolve, 0));
  const post = request.mock.calls.find(([, init]) => init.method === "POST")!;
  expect(post[0]).toBe("/v1/toggles");
  const saved = JSON.parse(String(post[1].body));
  expect(saved.pace_goal.profiles[saved.pace_goal.selected].strategy).toBe("optimal");
  localStorage.clear();
  await boot({}, true, saved);
  expect(select().selectedOptions[0].text).toBe("Optimal (Cost-Aware)");
});
it("keeps a custom goal and edits through failed writes and stale server reads", async () => {
  const offline = await boot({}, true, {}, false);
  choose(3);
  document.querySelector<HTMLInputElement>("[name=custom]")!.value = "Night";
  document.querySelector<HTMLButtonElement>("[value=copy]")!.click();
  document.querySelector<HTMLInputElement>("[name=budget]")!.value = "0";
  document.querySelector<HTMLButtonElement>("button")!.click();
  await new Promise(resolve => setTimeout(resolve, 0));
  expect(offline.mock.calls.filter(([, init]) => init.method === "POST")).toHaveLength(3);
  await boot();
  expect(select().selectedOptions[0].text).toBe("Night");
  expect(document.querySelector<HTMLInputElement>("[name=budget]")!.value).toBe("0");
  expect(lines()[1]).toContain("No eligible route");
});
it("does not invent pricing, quota or calibration", async () => {
  await boot({ codex: { ok: true, weekly_pct: null } }, false);
  expect(lines().join(" ")).not.toMatch(/0%|\$0/);
  expect(lines()[0]).toMatch(/pass rate unknown.*quota unknown.*API price unknown/);
});
it("uses online local for light only and banked quota over metered API", async () => {
  await boot({ codex: { ok: true, weekly_pct: 30, weekly_left_s: 7200 } });
  choose(3);
  refresh([{ id: "ollama", liveOnline: true }]);
  expect(lines()[0]).toContain("ollama · local");
  expect(lines()[1]).toContain("flat plan · 70% left · next reset 2h");
  expect(lines()[2]).toContain("codex · complex · flat plan");
});
it("excludes exhausted capacity and filters paid estimates by projected volume", async () => {
  await boot({ codex: { ok: true, weekly_pct: 100 } });
  expect(lines()[1]).toContain("API estimate · $4/M");
  document.querySelector<HTMLInputElement>("[name=budget]")!.value = "7";
  document.querySelector<HTMLInputElement>("[name=volume]")!.value = "2";
  refresh([]);
  expect(lines()[1]).toContain("No eligible route");
});
it("uses only the matching calibrated model", async () => {
  await boot({}, true, {}, true, [{ ...models[1], pass_rate: 0.9 }]);
  expect(lines()[1]).toContain("pass rate 90%");
  expect(lines()[2]).toContain("pass rate unknown");
});
it("renders the simple mount without a second grid and retains the pace controls anchor", async () => {
  await boot();
  expect(html).not.toContain("proQuotasMount");
  expect(html).toContain('const mountQ = $("paceGoal")');
  const mount = document.createElement("div");
  const summary = vi.fn();
  const render = html.slice(html.indexOf("function renderQuotas(force)"), html.indexOf("function renderPipeline()"));
  new Function("$", "state", "fwSliceFingerprint", "liveRenderFp", "syncTimelineQuotaSummary",
    render + ";renderQuotas(true)")((id: string) => id === "simpleQuotasMount" ? mount : null,
    { providers: [] }, JSON.stringify, {}, summary);
  expect(summary).toHaveBeenCalledOnce();
});

it("Optimal prefers measured capability to unmeasured local and skips stale capacity", async () => {
  await boot({ codex: { ok: true, stale: true, weekly_pct: 10 } }, true, {}, true,
    [{ ...models[0], pass_rate: 0.95 }]);
  refresh([{ id: "bonsai", liveOnline: true }]);
  expect(lines()[0]).toContain("bonsai");
  choose(3);
  expect(lines()[0]).toContain("API estimate");
  expect(lines()[0]).toContain("95%");
});

it("explains when monthly volume is needed to evaluate a budget", async () => {
  await boot({ codex: { ok: true, weekly_pct: 100 } });
  document.querySelector<HTMLInputElement>("[name=budget]")!.value = "25";
  refresh([]);
  expect(lines()[1]).toContain("enter monthly volume to evaluate budget");
});
