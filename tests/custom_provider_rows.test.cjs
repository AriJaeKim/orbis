"use strict";
// Custom provider rows: no invented readings, and the daemon record stays in step.
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");

const DIR = "web/assets/bundles/dashboard/";
const read = (file) => fs.readFileSync(DIR + file, "utf8").replace(/\r\n/g, "\n");
const plan = read("11-compute-prioritization-plan.js");
const form = read("47-handle-overview-block-toggle-click.js");
const cards = read("12-clamp-popover-to-viewport.js");
const html = fs.readFileSync("web/index.html", "utf8");

function between(source, start, end) {
  const a = source.indexOf(start);
  const b = source.indexOf(end, a + start.length);
  assert.ok(a >= 0 && b > a, start);
  return source.slice(a, b);
}
const flush = async () => { for (let i = 0; i < 4; i++) await new Promise(setImmediate); };
const reply = (status, body = {}) => ({ ok: status < 300, status, json: async () => body });

function harness({ fetch, demo = false, saved } = {}) {
  const store = saved ? { rows: JSON.stringify({ providers: saved }) } : {};
  const calls = [], toasts = [], fields = {};
  let submit;
  fields.addProviderForm = {
    classList: { toggle: () => true, remove() {} }, reset() {},
    addEventListener: (_, fn) => { submit = fn; }
  };
  const ctx = vm.createContext({
    window: {
      fwCustomProvidersPath: "/v1/providers/custom", fwDemoActive: () => demo,
      __fwReloadModelCatalog: () => { ctx.reloads++; },
      localStorage: { getItem: () => store.rows ?? null, setItem: (_, value) => { store.rows = value; } }
    },
    reloads: 0, CUSTOMIZE_STORAGE_KEY: "rows", PACE_MODES: ["Auto"], paceName: (p) => p,
    state: { providers: [], overviewBlocks: {} },
    $: (id) => fields[id] || null,
    saveLivePrefs() {}, applyOverviewBlockVisibility() {}, renderOverviewStatus() {}, renderQuotas() {},
    renderCustomizeModal() {}, showToast: (m) => toasts.push(m),
    fetch: async (url, init) => { calls.push({ url, method: init.method, body: init.body && JSON.parse(init.body) }); return fetch(url, init); }
  });
  vm.runInContext(
    between(plan, "  const PROVIDER_STATUS_UNKNOWN", "  function loadCustomization()") +
    between(plan, "  function applySavedProviderCustomization(", "  function applyOverviewBlockVisibility()") +
    between(form, "    // Custom providers live in the daemon.", '\n    wireAddProviderForm("addProviderToggleBtn"'), ctx);
  ctx.wireAddProviderForm("", "", "addProviderForm", "addProv");
  return {
    ctx, calls, toasts, store,
    add(values) {
      for (const [key, value] of Object.entries(values)) fields["addProv" + key] = { value };
      submit({ preventDefault() {} });
    },
    row: (id) => ctx.state.providers.find((p) => p.id === id),
    // What the next live refresh rebuilds from storage.
    reload() { ctx.state.providers = ctx.applySavedProviderCustomization([]); }
  };
}

test("a blank load stays unknown and a measured zero stays zero, before and after a reload", async () => {
  const h = harness({ fetch: async () => reply(201) });
  h.add({ Name: "Blank", Pct: "", Remaining: "" });
  h.add({ Name: "Zero", Pct: "0", Remaining: "Idle" });
  await flush();
  for (const when of ["added", "reloaded"]) {
    const facts = (id) => {
      const p = h.row(id);
      return [p.win5h, p.win7d, p.expected5h, p.expected7d, p.remainingText, p.resetText];
    };
    assert.deepEqual(facts("blank"), [null, null, null, null, "Status not reported", "Status not reported"], when);
    assert.deepEqual(facts("zero"), [0, null, null, null, "Idle", "Idle"], when);
    h.reload();
  }
  for (const id of ["addProvPct", "settingsAddProvPct"]) {
    assert.doesNotMatch(html.match(new RegExp('<input[^>]*id="' + id + '"[^>]*>'))[0], /\bvalue=/, id);
  }
});

test("readings an older version invented load as unknown, typed ones survive", () => {
  const old = (id, win5h, remainingText) => ({ id, name: id, custom: true, win5h, expected5h: 40, win7d: win5h, expected7d: 40, remainingText });
  const h = harness({ saved: [old("invented", 25, "Ready"), old("typed", 60, "4h left"), { id: "empty", custom: true, win5h: null }] });
  h.reload();
  const facts = (id) => [h.row(id).win5h, h.row(id).win7d, h.row(id).expected5h, h.row(id).remainingText];
  assert.deepEqual(facts("invented"), [null, null, null, "Status not reported"]);
  assert.deepEqual(facts("typed"), [60, null, null, "4h left"]);
  assert.deepEqual(facts("empty"), [null, null, null, "Status not reported"]);
});

test("a save the daemon never received is reported, survives a reload and can be retried", async () => {
  let online = false;
  const h = harness({ fetch: async () => { if (!online) throw new TypeError("Failed to fetch"); return reply(201); } });
  h.add({ Name: "Groq", Hosts: "https://api.groq.com/openai/v1", ApiKey: "FW_CUSTOM_KEY_GROQ", Model: "llama" });
  await flush();
  assert.ok(h.toasts.some((t) => /Groq is saved in this browser only \(daemon sync daemon unreachable\)/.test(t)), h.toasts.join());
  h.reload();
  assert.equal(h.row("groq").unsynced, true);
  online = true;
  assert.equal(await h.ctx.syncCustomProvider(h.row("groq")), true);
  assert.deepEqual(h.calls[1], h.calls[0], "the retry sends the same record");
  assert.deepEqual(h.calls[1].body, { id: "groq", display_name: "Groq", kind: "groq", base_url: "https://api.groq.com/openai/v1",
    api_key_env: "FW_CUSTOM_KEY_GROQ", default_model: "llama" });
  h.reload();
  assert.equal(h.row("groq").unsynced, false);
  assert.equal(h.ctx.reloads, 1);
  assert.match(cards, /p\.custom && p\.unsynced[\s\S]{0,200}data-cfw-prov-sync/);
  assert.match(form, /closest\("\[data-cfw-prov-sync\]"\)[\s\S]{0,400}syncCustomProvider\(prov\)/);
});

test("removal deletes the daemon record first and keeps the row when that fails", async () => {
  const rows = [{ id: "mine", name: "Mine", custom: true }];
  for (const [fetch, removed, toast] of [
    [async () => reply(200), true, /^Removed Mine$/],
    [async () => reply(404), true, /^Removed Mine$/],
    [async () => reply(503, { error: { code: "store_unavailable" } }), false, /Could not remove Mine \(HTTP 503 store_unavailable\)/],
    [async () => { throw new TypeError("offline"); }, false, /Could not remove Mine \(daemon unreachable\)/]
  ]) {
    const h = harness({ fetch, saved: rows });
    h.reload();
    await h.ctx.removeCustomProvider("mine");
    assert.deepEqual(h.calls, [{ url: "/v1/providers/custom/mine", method: "DELETE", body: undefined }]);
    assert.equal(!h.row("mine"), removed);
    assert.equal(!JSON.parse(h.store.rows).providers.length, removed);
    assert.match(h.toasts.at(-1), toast);
  }
  const demo = harness({ fetch: async () => { throw new Error("demo must not call the daemon"); }, demo: true, saved: rows });
  demo.reload();
  await demo.ctx.removeCustomProvider("mine");
  assert.equal(demo.row("mine"), undefined);
  assert.equal(demo.calls.length, 0);
});

test("custom cards say Unknown or Manual, never Live", () => {
  assert.match(cards, /const isUnk = !!p\.unknown \|\| \(!!p\.custom && !has5 && !has7\);/);
  assert.match(cards, /gapVal == null \? \(p\.custom \? "Manual" : "Live"\)/);
});

test("the saved model preference does not claim to route anything", () => {
  const at = html.indexOf('id="settingsDefaultModel"');
  const group = html.slice(html.lastIndexOf('<div class="setting-group"', at), at);
  assert.match(group, /Saved Model Preference[\s\S]*Saved in this browser only\. It does not change routing/);
});
