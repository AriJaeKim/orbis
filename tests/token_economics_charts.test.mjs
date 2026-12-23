import test from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import vm from "node:vm";

const html = readFileSync(new URL("../web/index.html", import.meta.url), "utf8");
const script = html.match(/<script id="fwTokenEconChartsScript">([\s\S]*?)<\/script>/)[1];
const orbisPanel = html.slice(html.indexOf('id="tab-constellation"'), html.indexOf('id="tab-constellation"') + 40000);

/* ---- minimal DOM double: enough tree, attributes, classes and events to render and inspect SVG ---- */
class Node {
  constructor(tag, ns = "html") {
    this.tag = tag; this.ns = ns; this.attrs = {}; this.children = []; this.dataset = {}; this.style = {};
    this.listeners = {}; this.hidden = false; this.disabled = false; this.tabIndex = 0; this._text = "";
    const owner = this;
    this.classList = {
      _set() { return new Set((owner.attrs.class || "").split(/\s+/).filter(Boolean)); },
      add(c) { const s = this._set(); s.add(c); owner.attrs.class = [...s].join(" "); },
      remove(c) { const s = this._set(); s.delete(c); owner.attrs.class = [...s].join(" "); },
      contains(c) { return this._set().has(c); },
      toggle(c, force) { const on = force === undefined ? !this.contains(c) : force; on ? this.add(c) : this.remove(c); return on; },
    };
  }
  get className() { return this.attrs.class || ""; }
  set className(v) { this.attrs.class = v; }
  get textContent() { return this._text + this.children.map(c => c.textContent).join(""); }
  set textContent(v) { this.children = []; this._text = String(v); }
  setAttribute(k, v) { this.attrs[k] = String(v); }
  getAttribute(k) { return this.attrs[k] ?? null; }
  removeAttribute(k) { delete this.attrs[k]; }
  append(...kids) { for (const k of kids) this.children.push(typeof k === "string" ? text(k) : k); }
  replaceChildren(...kids) { this.children = []; this._text = ""; this.append(...kids); }
  addEventListener(type, fn) { (this.listeners[type] ||= []).push(fn); }
  dispatch(type, ev = {}) { for (const fn of this.listeners[type] || []) fn({ ...ev, type, target: this }); }
  click() { if (!this.disabled) this.dispatch("click"); }
  focus() { this.focused = true; }
}
const text = value => { const n = new Node("#text"); n._text = String(value); return n; };
const walk = (node, fn) => { fn(node); node.children.forEach(c => walk(c, fn)); };
const findAll = (node, pred) => { const out = []; walk(node, n => { if (pred(n)) out.push(n); }); return out; };
const byClass = (node, cls) => findAll(node, n => n.classList.contains(cls));
const svgs = node => findAll(node, n => n.tag === "svg");
const titles = node => findAll(node, n => n.tag === "title").map(n => n.textContent);

function load({ ids = {}, storage = null } = {}) {
  const registry = { ...ids };
  const window = {
    dispatched: [],
    dispatchEvent(ev) { this.dispatched.push(ev.type); return true; },
  };
  if (storage) window.localStorage = { getItem: k => (k in storage ? storage[k] : null) };
  const document = {
    readyState: "complete",
    createElement: tag => new Node(tag),
    createElementNS: (ns, tag) => new Node(tag, ns),
    createTextNode: text,
    getElementById: id => registry[id] ?? null,
    addEventListener() {},
  };
  vm.runInNewContext(script, { document, window, Intl, Math, Number, Array, Set, Object, String, Date, console, Event: class { constructor(type) { this.type = type; } } });
  return { api: window.FwTokenEconCharts, window, document };
}

const completePayload = () => ({
  available: true,
  window: { since_day: "2026-12-11", until_day: "2026-12-12", read_at: "2026-12-12T12:00:00Z" },
  processed_tokens: 1000, cache_hit_pct: 88.9, cost_complete: true, total_cost_usd: 12.5,
  cost_by_type: { input: 2.5, cache_read: 4, cache_write: 1, output: 5, unsplit: 0 },
  daily: [
    { day: "2026-12-11", processed_tokens: 400, cache_hit_pct: 85, cost_complete: true, total_cost_usd: 5 },
    { day: "2026-12-12", processed_tokens: 600, cache_hit_pct: 90, cost_complete: true, total_cost_usd: 7.5 },
  ],
  by_provider: [{ provider: "claude", totals: { processed_tokens: 1000, cache_hit_pct: 88.9, cost_complete: true, total_cost_usd: 12.5 } }],
  by_model: [{ provider: "claude", model: "claude-opus-5-5", totals: { processed_tokens: 1000, cache_hit_pct: 88.9, cost_complete: true, total_cost_usd: 12.5 } }],
  by_range: {
    "7d": {
      totals: { processed_tokens: 600, cache_hit_pct: 90, cost_complete: true, total_cost_usd: 7.5 },
      cost_by_type: { input: 1.5, cache_read: 2, cache_write: 0.5, output: 3.5, unsplit: 0 },
      by_provider: [], by_model: [],
      daily: [{ day: "2026-12-12", processed_tokens: 600, cache_hit_pct: 90, cost_complete: true, total_cost_usd: 7.5 }],
    },
    all: {
      totals: { processed_tokens: 1000, cache_hit_pct: 88.9, cost_complete: true, total_cost_usd: 12.5 },
      cost_by_type: { input: 2.5, cache_read: 4, cache_write: 1, output: 5, unsplit: 0 },
      by_provider: [{ provider: "claude", totals: { processed_tokens: 1000, cache_hit_pct: 88.9, cost_complete: true, total_cost_usd: 12.5 } }],
      by_model: [{ provider: "claude", model: "claude-opus-5-5", totals: { processed_tokens: 1000, cache_hit_pct: 88.9, cost_complete: true, total_cost_usd: 12.5 } }],
      daily: [
        { day: "2026-12-11", processed_tokens: 400, cache_hit_pct: 85, cost_complete: true, total_cost_usd: 5 },
        { day: "2026-12-12", processed_tokens: 600, cache_hit_pct: 90, cost_complete: true, total_cost_usd: 7.5 },
      ],
    },
  },
});

const partialPayload = () => ({
  available: true,
  processed_tokens: 1000, cache_hit_pct: 88.9, cost_complete: false, unpriced_tokens: 100, unpriced_pct: 10,
  total_cost_usd: 0, priced_cost_usd: 12.5,
  priced_cost_by_type: { input: 2.5, cache_read: 4, cache_write: 1, output: 5, unsplit: 0 },
  daily: [
    { day: "2026-12-10", processed_tokens: 300, cache_hit_pct: null, cost_complete: false },
    { day: "2026-12-11", processed_tokens: 400, cache_hit_pct: 85, cost_complete: true, total_cost_usd: 5 },
    { day: "2026-12-12", processed_tokens: 300, cache_hit_pct: 90, cost_complete: false, priced_cost_usd: 7.5 },
  ],
  by_provider: [
    { provider: "claude", totals: { processed_tokens: 900, cache_hit_pct: 90, cost_complete: true, total_cost_usd: 12.5 } },
    { provider: "local", totals: { processed_tokens: 100, cache_hit_pct: 50, cost_complete: false, unpriced_tokens: 100 } },
    { provider: "mixed", totals: { processed_tokens: 50, cache_hit_pct: 70, cost_complete: false, priced_cost_usd: 1.25, unpriced_tokens: 10 } },
  ],
  by_model: [],
});

test("complete payload renders trend, donut, comparison bars and gauge as SVG", () => {
  const { api } = load();
  const root = api.buildCharts(completePayload(), "all");
  const charts = svgs(root);
  assert.equal(charts.length, 4, "trend + donut + comparison + gauge");
  assert.ok(charts.every(s => s.attrs.viewBox && s.attrs.role === "img" && s.attrs["aria-label"]), "responsive viewBox + accessible label");
  const cols = byClass(root, "fwte-col");
  assert.equal(cols.length, 2);
  assert.match(cols[1].children.find(c => c.tag === "title").textContent, /^2026-12-12 · 600 tok · cache hit 90% · \$7\.50$/);
  assert.equal(byClass(root, "fwte-line").length, 1, "cost line drawn through both known days");
  assert.equal(findAll(root, n => n.tag === "path" && n.attrs["data-type"]).length, 4, "zero-valued Unsplit gets no slice");
  assert.ok(root.textContent.includes("Cost by token type"));
  assert.ok(!root.textContent.includes("(priced subset)"));
  assert.ok(!root.textContent.includes("partial pricing"));
  assert.ok(root.textContent.includes("88.9%"), "gauge shows measured cache hit");
  assert.ok(root.textContent.includes("claude / claude-opus-5-5"));
  assert.equal(byClass(root, "fwte-hbar").length, 2, "one provider bar and one model bar");
});

test("range selection switches the scoped day list", () => {
  const { api } = load();
  assert.deepEqual([...api.availableRanges(completePayload())], ["7d", "all"]);
  assert.equal(byClass(api.buildCharts(completePayload(), "7d"), "fwte-col").length, 1);
  assert.equal(byClass(api.buildCharts(completePayload(), "30d"), "fwte-col").length, 2, "missing range falls back to All");
});

test("partial pricing stays honest: priced-subset labels, unpriced badges, and no fabricated $0", () => {
  const { api } = load();
  const root = api.buildCharts(partialPayload(), "all");
  const body = root.textContent;
  assert.ok(body.includes("Cost by token type (priced subset)"));
  assert.ok(body.includes("partial pricing · 10.0% unpriced"));
  assert.ok(body.includes("Excludes 100 tokens from unpriced models"));
  const tips = titles(root);
  assert.ok(tips.includes("2026-12-10 · 300 tok · cache hit — · unpriced (cost unknown)"), "unknown day is unpriced, never $0");
  assert.ok(tips.some(t => t.startsWith("2026-12-12") && t.includes("$7.50 (priced subset)")));
  assert.equal(byClass(root, "fwte-unpriced-mark").length, 1, "unknown day gets an x marker instead of a cost point");
  assert.equal(byClass(root, "fwte-dot-partial").length, 1, "partial day is a hollow marker");
  assert.equal(byClass(root, "fwte-line").length, 1, "line segment spans only the two priced days");
  const rowTexts = byClass(root, "fwte-row").map(r => r.textContent);
  assert.ok(rowTexts.some(t => t.includes("local") && t.includes("unpriced")), "fully unpriced provider shows an unpriced badge");
  assert.ok(rowTexts.some(t => t.includes("mixed") && t.includes("$1.25*")), "partially priced provider shows * priced subset");
  const dataText = [...titles(root), ...byClass(root, "fwte-row").map(r => r.textContent), ...byClass(root, "fwte-badge").map(r => r.textContent)].join(" | ");
  assert.ok(!/\$0(\.00)?(?!\d)/.test(dataText), "no data value rendered as $0, even though total_cost_usd was 0 with cost_complete=false");
  const legend = findAll(root, n => n.tag === "li").map(li => li.textContent);
  assert.ok(legend.some(t => t.startsWith("Unsplit") && t.includes("$0.00")), "a reported zero in the split is a measured $0");
  const unknownSplit = api.buildCharts({ available: true, cost_complete: false, priced_cost_by_type: { input: 2, output: null } }, "all");
  assert.ok(findAll(unknownSplit, n => n.tag === "li").some(li => li.textContent.startsWith("Output") && li.textContent.includes("—") && !li.textContent.includes("$0")), "null split value is unknown, never $0");
  assert.deepEqual({ ...api.costOf({ cost_complete: false, total_cost_usd: 0 }) }, { kind: "unknown", usd: null });
  assert.deepEqual({ ...api.costOf({ cost_complete: true, total_cost_usd: 0 }) }, { kind: "full", usd: 0 }, "a measured zero stays a measured zero");
});

test("unknown cache hit is not drawn as 0%", () => {
  const { api } = load();
  const payload = {
    available: true, cost_complete: true, cache_hit_pct: null,
    daily: [], by_provider: [], by_model: [],
  };
  const root = api.buildCharts(payload, "all");
  assert.ok(root.textContent.includes("unknown (not 0%)"));
  assert.ok(!root.textContent.includes("0%") || root.textContent.includes("unknown (not 0%)"));
  const arcs = findAll(root, n => n.tag === "path" && n.attrs.stroke
    && n.attrs["stroke-linecap"] === "round" && n.attrs.fill === "none");
  assert.equal(arcs.length, 0, "no value arc for unknown");
  assert.equal(byClass(root, "fwte-goal").length, 1, "goal marker still marks target");
  assert.equal(byClass(root, "fwte-goal-cue").length, 0, "no target cue when unknown");
  assert.ok(!root.textContent.includes("Below 90% goal"));
  assert.ok(!root.textContent.includes("On target"));
});

test("gauge renders 90% optimal goal marker, honest status cue, and clear subtitle", () => {
  const { api } = load();
  assert.equal(api.CACHE_HIT_OPTIMAL_GOAL_PCT, 90);
  const G = api.GEOM.gauge;
  const lowRoot = api.buildCharts(completePayload(), "all");
  const goal = byClass(lowRoot, "fwte-goal")[0];
  assert.equal(goal.attrs["data-goal-pct"], "90");
  const tick = byClass(goal, "fwte-goal-tick")[0];
  const dot = byClass(goal, "fwte-goal-dot")[0];
  const lbl = byClass(goal, "fwte-goal-lbl")[0];
  assert.equal(tick.tag, "line");
  assert.equal(dot.tag, "circle");
  assert.equal(lbl.textContent, "Goal 90%");
  const th = Math.PI * (1 - 90 / 100);
  const rOut = G.r + G.stroke / 2 + G.tickOut;
  assert.ok(Math.abs(Number(tick.attrs.x2) - (G.w / 2 + rOut * Math.cos(th))) < 0.05);
  assert.ok(Math.abs(Number(tick.attrs.y2) - (G.cy - rOut * Math.sin(th))) < 0.05);
  assert.equal(dot.attrs.cx, tick.attrs.x2);
  assert.equal(dot.attrs.cy, tick.attrs.y2);
  const sub = byClass(lowRoot, "fwte-gauge-sub")[0];
  assert.equal(sub.textContent, "of input served from cache");
  assert.ok(Number(sub.attrs.y) >= G.cy + G.stroke / 2 + 12, "subtitle clears arc tips");
  const lowCue = byClass(lowRoot, "fwte-goal-cue")[0];
  assert.ok(lowCue.classList.contains("is-low"));
  assert.equal(lowCue.textContent, "Below 90% goal");
  const okRoot = api.buildCharts(completePayload(), "7d");
  const okCue = byClass(okRoot, "fwte-goal-cue")[0];
  assert.ok(okCue.classList.contains("is-ok"));
  assert.equal(okCue.textContent, "On target · Goal 90%");
});

test("gauge goal supports local override and ignores invalid values", () => {
  const custom = load({ storage: { fw_cache_hit_goal_pct: "80" } }).api;
  const g1 = custom.gaugeChart({ totals: { cache_hit_pct: 85 } });
  assert.equal(byClass(g1, "fwte-goal")[0].attrs["data-goal-pct"], "80");
  assert.equal(byClass(g1, "fwte-goal-lbl")[0].textContent, "Goal 80%");
  assert.equal(byClass(g1, "fwte-goal-cue")[0].textContent, "On target · Goal 80%");
  for (const bad of ["", "0", "-5", "101", "nope"]) {
    const fallback = load({ storage: { fw_cache_hit_goal_pct: bad } }).api;
    const g = fallback.gaugeChart({ totals: { cache_hit_pct: 85 } });
    assert.equal(byClass(g, "fwte-goal")[0].attrs["data-goal-pct"], "90");
  }
});

test("mobile Token Economics cards reserve right padding for floating controls", () => {
  const style = html.match(/<style id="fwTokenEconChartsStyle">([\s\S]*?)<\/style>/)[1];
  assert.match(style, /@media\s*\(max-width:\s*768px\)/);
  assert.match(style, /\.fwte-card,\s*\.fwte-toolbar\s*\{[^}]*padding-right:/);
});

test("empty and unavailable states render honestly with no SVG chart and no invented numbers", () => {
  const { api } = load();
  for (const payload of [null, undefined, { available: false }]) {
    const root = api.buildCharts(payload, "all");
    assert.equal(svgs(root).length, 0);
    assert.equal(byClass(root, "fwte-empty").length, 1);
    assert.ok(!/\$\d/.test(root.textContent), "no dollar figure in an empty state");
  }
  const host = new Node("div");
  const ctl = api.mount(host, {});
  for (const status of ["off", "loading", "unavailable", "error", "idle"]) {
    api.publish({ status, data: completePayload() });
    assert.equal(svgs(host).length, 0, status + " must not draw charts even if stale data is passed");
    assert.equal(byClass(host, "fwte-empty")[0].dataset.state, status);
    assert.ok(!/\$\d/.test(host.textContent));
  }
  ctl.destroy();
});

test("one published payload feeds every mount; mounts keep their own range and never fetch", () => {
  const { api } = load();
  const a = new Node("div"), b = new Node("div");
  api.mount(a, { range: "all" });
  api.mount(b, { range: "all" });
  api.publish({ status: "ready", data: completePayload() });
  assert.equal(byClass(a, "fwte-col").length, 2);
  assert.equal(byClass(b, "fwte-col").length, 2);
  findAll(b, n => n.dataset.range === "7d")[0].click();
  assert.equal(byClass(b, "fwte-col").length, 1, "b switched to 7d");
  assert.equal(byClass(a, "fwte-col").length, 2, "a unaffected");
  assert.ok(!/\bfetch\s*\(/.test(script), "chart module never fetches; the panel owns the single /v1/token-economics read");
  let refreshes = 0;
  api.setRefresher(() => { refreshes++; });
  findAll(a, n => n.dataset.fwteRefresh)[0].click();
  assert.equal(refreshes, 1, "Orbis refresh reuses the panel's loader");
});

test("Orbis #tab-constellation ships the 3D Orbit | Token Economics switcher and mount", () => {
  for (const id of ["orbViewSwitch", "orb-view-orbit", "orb-view-tokecon", "orbTokEconMount", "orb-stage-wrap"]) {
    assert.ok(orbisPanel.includes(`id="${id}"`), `#tab-constellation is missing #${id}`);
  }
  assert.match(orbisPanel, /id="orb-view-orbit"[^>]*aria-selected="true"[^>]*>3D Orbit</);
  assert.match(orbisPanel, /id="orb-view-tokecon"[^>]*aria-selected="false"[^>]*>Token Economics</);
  assert.match(orbisPanel, /id="orbTokEconMount"[^>]*hidden/);
  assert.ok(html.indexOf("window.FwTokenEconCharts") > 0);
  assert.ok(/charts\(\)\?\.buildCharts\(data, activeRange\)/.test(html), "panel renders through the shared module");
  assert.ok(/share\(\{ status: "ready", data \}\)/.test(html), "panel publishes its single read to the shared store");
});

test("Orbis view toggle renders the shared charts and restores 3D Orbit cleanly", () => {
  const ids = Object.fromEntries(["orbViewSwitch", "orb-stage-wrap", "orbStageShell", "orbTokEconMount", "orb-view-orbit", "orb-view-tokecon"].map(id => [id, new Node("div")]));
  ids.orbTokEconMount.hidden = true;
  ids["orb-view-orbit"].classList.add("is-active");
  ids["orb-view-orbit"].setAttribute("aria-selected", "true");
  const { api, window } = load({ ids });
  assert.ok(window.FwTokenEconCharts && typeof window.FwTokenEconCharts.mount === "function", "module exposed on window");
  const view = api.orbisView;
  assert.ok(view, "bound to the Orbis markup");
  const { "orb-stage-wrap": wrap, orbStageShell: shell, orbTokEconMount: host, "orb-view-orbit": orbit, "orb-view-tokecon": econ } = ids;

  api.publish({ status: "ready", data: completePayload() });
  assert.equal(host.hidden, true, "3D Orbit is the default view");
  econ.click();
  assert.equal(view.getView(), "tokecon");
  assert.ok(wrap.classList.contains("is-tokecon"));
  assert.equal(host.hidden, false);
  assert.equal(shell.dataset.orbView, "tokecon");
  assert.equal(econ.getAttribute("aria-selected"), "true");
  assert.equal(orbit.getAttribute("aria-selected"), "false");
  assert.equal(svgs(host).length, 4, "live shared data rendered in the Orbis stage");
  assert.ok(findAll(host, n => n.dataset.range).length >= 2, "own 7d / All range controls");
  findAll(host, n => n.dataset.range === "7d")[0].click();
  assert.equal(byClass(host, "fwte-col").length, 1);

  api.publish({ status: "off" });
  assert.equal(svgs(host).length, 0, "going off clears charts instead of showing stale numbers");

  orbit.click();
  assert.equal(view.getView(), "orbit");
  assert.ok(!wrap.classList.contains("is-tokecon"));
  assert.equal(host.hidden, true);
  assert.equal(shell.dataset.orbView, "orbit");
  assert.equal(orbit.getAttribute("aria-selected"), "true");
  assert.equal(econ.getAttribute("aria-selected"), "false");
  assert.ok(window.dispatched.includes("resize"), "3D stage is told to re-measure");
});

test("Orbis toggle preserves a flowchart view it interrupted", () => {
  const ids = Object.fromEntries(["orbViewSwitch", "orb-stage-wrap", "orbStageShell", "orbTokEconMount", "orb-view-orbit", "orb-view-tokecon"].map(id => [id, new Node("div")]));
  ids["orb-stage-wrap"].classList.add("is-flowchart");
  const { api } = load({ ids });
  api.orbisView.setView("tokecon");
  assert.ok(!ids["orb-stage-wrap"].classList.contains("is-flowchart"), "flowchart rule would hide the mount");
  api.orbisView.setView("orbit");
  assert.ok(ids["orb-stage-wrap"].classList.contains("is-flowchart"), "flowchart restored");
});

test("priced shares keep tiny, zero and unknown amounts distinct and give concrete next steps", () => {
  const { api } = load();
  const payload = partialPayload();
  payload.priced_cost_by_type = { input: 1, output: 3, cache_read: 0.001, cache_write: 0, unsplit: null };
  const root = api.buildCharts(payload, "all");
  const legend = byClass(root, "fwte-donut-legend")[0];
  const values = byClass(legend, "fwte-dim").map(el => el.textContent);
  assert.deepEqual(values, ["25.0%", "<0.1%", "0.0%", "75.0%", "—"]);
  assert.match(legend.textContent, /\$1\.0025\.0%/);
  const guide = byClass(root, "tok-split-guide")[0].textContent;
  for (const tip of ["same order", "trim logs", "request a diff"]) assert.ok(guide.includes(tip));
});

test("token mix shows each type's share and flags uncached input above the 20% target", () => {
  const { api } = load();
  const scope = { totals: { processed_tokens: 1000, uncached_input_tokens: 250, cached_input_tokens: 600,
    cache_write_tokens: 50, output_tokens: 100, cost_complete: true },
    cost_by_type: { input: 5, cache_read: 2, cache_write: 1, output: 2, unsplit: 0 } };
  const mix = api.tokenTypeShares(scope);
  assert.equal(api.UNCACHED_INPUT_TARGET_PCT, 20);
  assert.deepEqual(JSON.parse(JSON.stringify(mix.rows.map(r => [r.key, r.tokenPct, r.costPct]))),
    [["input", 25, 50], ["cache_read", 60, 20], ["cache_write", 5, 10], ["output", 10, 20]]);
  assert.equal(mix.overTarget, true);
  const panel = api.tokenMixPanel(scope);
  assert.ok(panel.classList.contains("is-over-target"));
  const flagged = byClass(panel, "fwte-mix-row").filter(r => r.classList.contains("is-over-target"));
  assert.deepEqual(flagged.map(r => r.dataset.type), ["input"]);
  assert.match(byClass(panel, "fwte-mix-note")[0].textContent, /above the 20% target \(25\.0% of tokens, 50\.0% of cost\)/);

  scope.totals.uncached_input_tokens = 200;
  scope.totals.cached_input_tokens = 650;
  scope.cost_by_type = { input: 2, cache_read: 5, cache_write: 1, output: 2, unsplit: 0 };
  const within = api.tokenMixPanel(scope);
  assert.equal(api.tokenTypeShares(scope).overTarget, false, "exactly 20% is within target");
  assert.match(byClass(within, "fwte-mix-note")[0].textContent, /within the 20% target/);
});

test("token mix reports missing fields as unknown and never as 0%", () => {
  const { api } = load();
  const partial = api.tokenTypeShares({ totals: { processed_tokens: 1000, uncached_input_tokens: 100, output_tokens: 0,
    cost_complete: false }, cost_by_type: null, priced_cost_by_type: { input: 1, cache_read: 1, cache_write: 1, output: 1, unsplit: 0 } });
  assert.deepEqual(JSON.parse(JSON.stringify(partial.rows.map(r => r.tokenPct))), [10, null, null, 0]);
  assert.equal(partial.costScope, "partial");
  assert.deepEqual(JSON.parse(JSON.stringify(partial.rows.map(r => r.costPct))), [25, 25, 25, 25]);
  assert.equal(partial.overTarget, true, "a known cost share above target is flagged");

  const empty = api.tokenMixPanel({ totals: { processed_tokens: 0 }, cost_by_type: { input: 1 } });
  const cells = byClass(empty, "mono").map(n => n.textContent);
  assert.equal(cells.length, 8);
  assert.ok(cells.every(c => c === "unknown"), cells.join());
  assert.equal(empty.classList.contains("is-over-target"), false);
  assert.match(byClass(empty, "fwte-mix-note")[0].textContent, /share is unknown/);
  assert.doesNotMatch(empty.textContent, /\b0%/);
});

test("unreported calendar days stay visible as gaps, never as zero", () => {
  const { api, window } = load();
  const day = (d, tok, usd) => ({ day: d, processed_tokens: tok, cache_hit_pct: 80, cost_complete: true, total_cost_usd: usd });
  const daily = [day("2026-02-27", 100, 1), day("2026-02-28", 200, 2), day("2026-03-03", 300, 3), day("2026-03-04", 400, 4)];
  const root = api.buildCharts({ available: true, processed_tokens: 1000, cost_complete: true, total_cost_usd: 10, daily }, "all");
  const cols = byClass(root, "fwte-col");
  assert.deepEqual(cols.map(c => c.dataset["day"] ?? c.getAttribute("data-day")),
    ["2026-02-27", "2026-02-28", "2026-03-01", "2026-03-02", "2026-03-03", "2026-03-04"]);
  const gaps = byClass(root, "fwte-col-gap");
  assert.equal(gaps.length, 2);
  for (const gap of gaps) {
    assert.match(gap.getAttribute("aria-label"), /not reported$/);
    assert.equal(byClass(gap, "fwte-bar").length, 0);
  }
  assert.equal(byClass(root, "fwte-line").length, 2, "cost line breaks across the gap");
  assert.equal(byClass(root, "fwte-unpriced-mark").length, 0, "a gap is not an unpriced day");
  assert.match(root.textContent, /6 days \(2 not reported\)/);
  assert.equal(window.fwTokenEconFillDayGaps(daily)[2].processed_tokens, undefined);
});
