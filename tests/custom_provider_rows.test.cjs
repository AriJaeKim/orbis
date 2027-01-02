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
const sync = read("61-custom-provider-sync.js");
const cards = read("12-clamp-popover-to-viewport.js");
const html = require("./support/web_page.cjs").rawPage();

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
    sync + between(form, "    // \"+ Add Provider\" form", '\n    wireAddProviderForm("addProviderToggleBtn"'), ctx);
  ctx.wireAddProviderForm("", "", "addProviderForm", "addProv");
  return {
    ctx, calls, toasts, store,
    add(values) {
      for (const [key, value] of Object.entries(values)) fields["addProv" + key] = { value };
      submit({ preventDefault() {} });
    },
    row: (id) => ctx.state.providers.find((p) => p.id === id),
    // What the next live refresh rebuilds from storage.
    reload(live = []) { ctx.state.providers = ctx.applySavedProviderCustomization(live); }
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
  assert.doesNotMatch(html, /id="addProvPct"/);
  for (const id of ["settingsAddProvPct"]) {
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
    await h.ctx.deleteCustomProvider("mine");
    assert.deepEqual(h.calls, [{ url: "/v1/providers/custom/mine", method: "DELETE", body: undefined }]);
    assert.equal(!h.row("mine"), removed);
    assert.equal(!JSON.parse(h.store.rows).providers.length, removed);
    assert.match(h.toasts.at(-1), toast);
  }
  const demo = harness({ fetch: async () => { throw new Error("demo must not call the daemon"); }, demo: true, saved: rows });
  demo.reload();
  await demo.ctx.deleteCustomProvider("mine");
  assert.equal(demo.row("mine"), undefined);
  assert.equal(demo.calls.length, 0);
});

const settle = () => {
  let done;
  const promise = new Promise((resolve) => { done = resolve; });
  return { promise, done };
};
const saved = [{ id: "mine", name: "Mine", custom: true, kind: "groq", unsynced: true }];

test("reserved names never persist, and old invalid browser rows can be discarded offline", async () => {
  const ids = [
    "schema_version", "custom", "ingest", "auth", "test", "script", "pacing-mode",
    "openai", "anthropic", "auto", "local", "qwen4", "qwen4_local", "colibri", "bonsai", "colab",
    "qwen4_colab", "colab_t4", "claude", "codex", "agy", "antigravity", "gemini", "freehand"
  ];
  const h = harness();
  for (const id of ids) h.add({ Name: id.toUpperCase() });
  await flush();
  assert.equal(h.store.rows, undefined);
  assert.equal(h.ctx.state.providers.length, 0);
  assert.equal(h.calls.length, 0);
  assert.equal(h.toasts.filter((m) => /reserved/.test(m)).length, ids.length);
  const old = harness({ saved: ids.map((id) => ({ ...saved[0], id })) });
  old.reload();
  for (const id of ids) {
    assert.ok(old.row(id));
    await old.ctx.deleteCustomProvider(id);
  }
  old.reload();
  assert.equal(old.calls.length, 0);
  assert.equal(old.ctx.state.providers.length, 0);
});

test("live provider IDs cannot shadow a saved custom retry on reload", async () => {
  const h = harness({ fetch: async () => reply(503) });
  const live = [{ id: "ollama", name: "Ollama Local" }, { id: "vendor", name: "Vendor" }];
  for (const name of ["Ollama", "T3 Code", "Claude Code", "OpenAI Codex"]) h.add({ Name: name });
  h.reload(live);
  h.add({ Name: "Vendor" });
  assert.equal(h.store.rows, undefined);
  assert.equal(h.toasts.filter((m) => /reserved/.test(m)).length, 5);
  h.add({ Name: "My Ollama", Model: "mini" });
  await flush();
  h.reload(live);
  assert.deepEqual(h.calls.map((c) => c.body.id), ["my-ollama"]);
  assert.equal(h.ctx.state.providers.length, 3);
  assert.equal(h.row("ollama").name, "Ollama Local");
  assert.equal(h.row("my-ollama").unsynced, true);
  assert.equal(h.row("my-ollama").defaultModel, "mini");
});

test("reloading during a pending save preserves Retry and the exact request", async () => {
  const slow = settle();
  const h = harness({ fetch: () => slow.promise });
  h.add({ Name: "Mine", Hosts: "https://example.org", Model: "tiny" });
  const persisted = JSON.parse(h.store.rows).providers;
  assert.equal(persisted[0].unsynced, true, "saved synchronously before the request starts");
  await flush();
  const reload = harness({ saved: persisted, fetch: async () => reply(201) });
  reload.reload();
  assert.equal(reload.row("mine").unsynced, true);
  assert.equal(await reload.ctx.syncCustomProvider(reload.row("mine")), true);
  assert.deepEqual(reload.calls, h.calls);
  reload.reload();
  assert.equal(reload.row("mine").unsynced, false);
  slow.done(reply(201));
  await flush();
});

test("only the newest matching save can clear a pending edit", async () => {
  const first = settle(), last = settle();
  const h = harness({ fetch: (_, init) => JSON.parse(init.body).default_model === "first" ? first.promise : last.promise });
  h.add({ Name: "Mine", Model: "first" });
  await flush();
  h.add({ Name: "Mine", Model: "second" });
  first.done(reply(201));
  await flush();
  h.reload();
  assert.equal(h.row("mine").defaultModel, "second");
  assert.equal(h.row("mine").unsynced, true);
  assert.equal(h.calls.length, 2);
  last.done(reply(201));
  await flush();
  h.reload();
  assert.equal(h.row("mine").unsynced, false);
});

test("a removal waits for a slow save of the same provider, so the daemon ends without it", async () => {
  const slow = settle(), daemon = new Set();
  const h = harness({ saved, fetch: async (url, init) => {
    if (init.method === "POST") { await slow.promise; daemon.add("mine"); return reply(201); }
    return daemon.delete("mine") ? reply(200) : reply(404);
  } });
  h.reload();
  const save = h.ctx.syncCustomProvider(h.row("mine"));
  const removal = h.ctx.deleteCustomProvider("mine");
  const other = h.ctx.deleteCustomProvider("other");
  await other;
  assert.deepEqual(h.calls.map((c) => c.method), ["POST"], "only the same provider waits");
  slow.done();
  assert.equal(await save, false, "a replaced save does not report success");
  await removal;
  assert.deepEqual(h.calls.map((c) => c.method), ["POST", "DELETE"]);
  assert.deepEqual([daemon.size, h.row("mine")], [0, undefined]);
  assert.deepEqual(h.toasts, ["Removed Mine"]);
});

test("a failed save that a removal replaced stays quiet, but the kept row is still unsynced", async () => {
  const slow = settle();
  const h = harness({ saved: [{ ...saved[0], unsynced: false }], fetch: async (url, init) => {
    if (init.method === "POST") { await slow.promise; throw new TypeError("offline"); }
    return reply(503);
  } });
  h.reload();
  const changes = [h.ctx.syncCustomProvider(h.row("mine")), h.ctx.deleteCustomProvider("mine")];
  slow.done();
  await Promise.all(changes);
  assert.equal(h.row("mine").unsynced, true);
  assert.deepEqual(h.toasts, ["Could not remove Mine (HTTP 503)"]);
});

test("a provider added again during its removal is kept and saved last", async () => {
  const slow = settle();
  const h = harness({ saved: [{ ...saved[0], id: "groq", name: "Groq" }], fetch: async (url, init) => {
    if (init.method === "DELETE") await slow.promise;
    return reply(200);
  } });
  h.reload();
  const removal = h.ctx.deleteCustomProvider("groq");
  h.add({ Name: "Groq", Hosts: "https://api.groq.com/openai/v1", Model: "llama" });
  slow.done();
  await removal;
  await flush();
  assert.deepEqual(h.calls.map((c) => c.method), ["DELETE", "POST"]);
  assert.equal(h.row("groq").defaultModel, "llama");
  assert.ok(!h.toasts.some((t) => t.startsWith("Removed")), h.toasts.join());
});

test("Retry and remove work again after the daemon refused", async () => {
  const h = harness({ saved, fetch: async () => reply(503) });
  h.reload();
  vm.runInContext(between(form, "    const disableDuring", '    if ($("customizeProvidersList"))') +
    "\nthis.click = handleCustomizeProviderListClick;", h.ctx);
  for (const attr of ["data-cfw-prov-sync", "data-cfw-prov-del"]) {
    const btn = { disabled: false, getAttribute: () => "mine" };
    h.ctx.click({ target: { closest: (selector) => selector === "[" + attr + "]" ? btn : null } });
    assert.equal(btn.disabled, true, attr);
    await flush();
    assert.equal(btn.disabled, false, attr);
  }
  assert.deepEqual(h.calls.map((c) => c.method), ["POST", "DELETE"]);
});

test("the provider list is drawn again when only the unsynced mark changes", () => {
  const host = {};
  let draws = 0;
  const ctx = vm.createContext({
    state: { overviewBlocks: {}, providers: [{ id: "mine", custom: true }] }, isGuideDismissed: () => true,
    $: (id) => ({ customizeFwBackdrop: { classList: { contains: () => true } }, customizeProvidersList: host })[id],
    renderCustomizeProvidersIntoHost: () => { draws++; }
  });
  vm.runInContext(between(cards, "  const customizeVersions", "  function openCustomizeFw("), ctx);
  ctx.renderCustomizeModal();
  ctx.renderCustomizeModal();
  assert.equal(draws, 1);
  ctx.state.providers[0].unsynced = true;
  ctx.renderCustomizeModal();
  assert.equal(draws, 2);
});

test("custom cards say Unknown or Manual, never Live", () => {
  assert.match(cards, /const isUnk = !!p\.unknown \|\| \(!!p\.custom && !has5 && !has7\);/);
  assert.match(cards, /gapVal == null \? \(p\.custom \? "Manual" : "Live"\)/);
});

test("the saved model preference describes daemon sync and Auto routing default behavior", () => {
  const at = html.indexOf('id="settingsDefaultModel"');
  const group = html.slice(html.lastIndexOf('<div class="setting-group"', at), at);
  assert.match(group, /Saved Model Preference[\s\S]*Synced to the daemon \(with local fallback when offline\) and used as the default model/);
});
