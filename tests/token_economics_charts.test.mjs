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
  get lastChild() { return this.children.at(-1); }
  get valueAsNumber() { return this.value === "" ? NaN : Number(this.value); }
  querySelectorAll(selector) { return findAll(this, n => selector.split(", ").includes(n.tag)); }
}
const text = value => { const n = new Node("#text"); n._text = String(value); return n; };
const walk = (node, fn) => { fn(node); node.children.forEach(c => walk(c, fn)); };
const findAll = (node, pred) => { const out = []; walk(node, n => { if (pred(n)) out.push(n); }); return out; };
const byClass = (node, cls) => findAll(node, n => n.classList.contains(cls));
const svgs = node => findAll(node, n => n.tag === "svg");
const titles = node => findAll(node, n => n.tag === "title").map(n => n.textContent);

function load({ ids = {} } = {}) {
  const registry = { ...ids };
  const window = { dispatched: [], dispatchEvent(ev) { this.dispatched.push(ev.type); return true; } };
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
  const root = api.buildCharts({ available: true, cost_complete: true, cache_hit_pct: null, daily: [], by_provider: [], by_model: [] }, "all");
  assert.ok(root.textContent.includes("unknown (not 0%)"));
  assert.ok(!root.textContent.includes("0%") || root.textContent.includes("unknown (not 0%)"));
  assert.equal(findAll(root, n => n.tag === "path" && n.attrs.stroke && n.attrs.stroke !== undefined && n.attrs["stroke-linecap"] === "round" && n.attrs.fill === "none").length, 0, "no value arc for unknown");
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

const initStart = html.indexOf("function initTokenEconomics()");
const initPanel = html.slice(initStart, html.indexOf("function toast(", initStart));
const settle = () => new Promise(resolve => setImmediate(resolve));

test("the complete script enclosing the economics panel parses", () => {
  const start = html.lastIndexOf("<script", initStart);
  new vm.Script(html.slice(html.indexOf(">", start) + 1, html.indexOf("</script>", initStart)));
});

async function panel(split, enabled = true, total = 100, patchResponse) {
  const body = new Node("div"), writes = [];
  const ids = { tokenEconomicsBody: body };
  for (const id of ["tokEconEnabled", "tokEconRefresh", "tokEconStatus", "tokEconSub"]) ids[id] = new Node("div");
  const { document } = load({ ids });
  document.createDocumentFragment = () => new Node("fragment");
  const profile = { id: "api_pay_per_token", name: "API · Pay-Per-Token", input_pct: 10, cache_read_pct: 35, cache_write_pct: 15, output_pct: 40 };
  const settings = { token_cache_economics_enabled: true, token_cost_targets: {
    enabled, active_profile_id: profile.id, profiles: [profile, { ...profile, id: "subscription_quota", name: "Subscription · Quota-Weighted", input_pct: 5, cache_read_pct: 50, output_pct: 30 }]
  }};
  const fetch = async (url, opts) => {
    if (url === "/v1/token-economics") {
      const scope = { total_cost_usd: total, cost_by_type: split };
      const by_range = patchResponse && { all: scope, "7d": scope };
      return { ok: true, json: async () => ({ available: true, ...scope, by_range }) };
    }
    assert.equal(url, "/api/toggles");
    assert.equal(opts.method, "PATCH");
    const patch = JSON.parse(opts.body);
    writes.push(patch);
    if (patchResponse && patch.token_cost_targets) return patchResponse;
    Object.assign(settings, patch);
    return { ok: true, json: async () => ({ toggles: settings }) };
  };
  vm.runInNewContext(initPanel + "initTokenEconomics()", {
    document, window: {}, fetch, AbortController, crypto: globalThis.crypto,
    serverToggles: async () => settings, localStorage: { getItem: () => "true" }
  });
  await settle();
  const button = label => findAll(body, n => n.tag === "button" && n.textContent === label)[0];
  return { body, writes, button, toggle: ids.tokEconEnabled };
}

const mix = { input: 20, cache_read: 35, cache_write: 15, output: 30 };
test("opt in, compare aligned cost segments, select a profile, opt out", async () => {
  const { body, writes, button } = await panel(mix, false);
  assert.equal(byClass(body, "tok-split-bar").length, 1);
  button("Target Ratios").click();
  await settle();
  const [actual, target] = byClass(body, "tok-split-bar");
  assert.deepEqual(actual.children.map(n => n.style.background), target.children.map(n => n.style.background));
  assert.deepEqual(target.children.map(n => n.style.width), ["10%", "35%", "15%", "40%"]);
  assert.deepEqual(byClass(body, "tok-delta").map(n => n.textContent), ["+10.0pp", "0.0pp", "0.0pp", "-10.0pp"]);
  const [select] = body.querySelectorAll("select");
  assert.match(byClass(body, "tok-target-message").at(-1).textContent, /API dollars/);
  select.value = "subscription_quota";
  select.dispatch("change");
  await settle();
  assert.equal(writes.at(-1).token_cost_targets.active_profile_id, "subscription_quota");
  assert.match(byClass(body, "tok-target-message").at(-1).textContent, /weekly quotas/);
  button("Target Ratios").click();
  await settle();
  assert.equal(writes.at(-1).token_cost_targets.enabled, false);
  assert.equal(byClass(body, "tok-delta").length, 0);
});

test("no invented shares for missing, zero or unsplit costs", async () => {
  for (const split of [null, { input: 0, output: 0, cache_read: 0, cache_write: 0 }, { ...mix, unsplit: 5 }]) {
    const { body } = await panel(split);
    assert.deepEqual(byClass(body, "tok-delta").map(n => n.textContent), Array(4).fill("\u2014"));
  }
});

test("custom profile requires a valid sum, saves only targets, and can be deleted", async () => {
  const { body, writes, button } = await panel(mix);
  button("+ Custom Profile").click();
  const [name, input, read] = body.querySelectorAll("input");
  const controls = byClass(body, "tok-target-controls").at(-1);
  name.value = "Local";
  input.value = "15";
  controls.dispatch("input");
  assert.equal(button("Save").disabled, true);
  read.value = "30";
  controls.dispatch("input");
  button("Save").click();
  await settle();
  assert.deepEqual(Object.keys(writes[0]), ["token_cost_targets"]);
  const saved = writes[0].token_cost_targets;
  assert.match(saved.active_profile_id, /^custom-/);
  assert.deepEqual(saved.profiles.at(-1), { id: saved.active_profile_id, name: "Local", input_pct: 15, cache_read_pct: 30, cache_write_pct: 15, output_pct: 40 });
  button("Edit").click();
  button("Delete").click();
  await settle();
  assert.equal(writes.at(-1).token_cost_targets.profiles.length, 2);
  button("Edit").click();
  assert.equal(button("Delete"), undefined);
});

test("zero total suppresses shares and deltas despite a rounding residual", async () => {
  const residual = { input: 0.0000005, output: 0, cache_read: 0, cache_write: 0 };
  const { body } = await panel(residual, true, 0);
  const off = await panel(residual, false, 0);
  for (const root of [body, off.body]) {
    assert.equal(byClass(root, "tok-split-bar")[0].children.length, 0);
  }
  assert.doesNotMatch(body.textContent, /100%/);
  assert.deepEqual(byClass(body, "tok-delta").map(n => n.textContent), Array(4).fill("\u2014"));
});

test("failed save restores live controls after a range switch", async () => {
  let finish;
  const response = new Promise(resolve => { finish = resolve; });
  const { body, button } = await panel(mix, true, 100, response);
  const original = button("Target Ratios");
  original.click();
  button("7D").click();
  assert.notEqual(button("Target Ratios"), original);
  assert.equal(button("Target Ratios").disabled, true);
  finish({ ok: false });
  await settle();
  assert.equal(button("Target Ratios").disabled, false);
  assert.equal(body.querySelectorAll("select")[0].disabled, false);
  assert.match(byClass(body, "tok-target-message")[0].textContent, /Could not save/);
});

test("failed target save leaves disabled telemetry empty after a range switch", async () => {
  let finish;
  const response = new Promise(resolve => { finish = resolve; });
  const { body, button, toggle } = await panel(mix, true, 100, response);
  button("Target Ratios").click();
  button("7D").click();
  toggle.checked = false;
  toggle.dispatch("change");
  await settle();
  assert.equal(body.children.length, 0);
  finish({ ok: false });
  await settle();
  assert.equal(body.children.length, 0);
});
