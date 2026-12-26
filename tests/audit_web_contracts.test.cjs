"use strict";
// Regression tests for the web/daemon contract gaps found by the feature-reality audit
// (gaps #1 engine Apply, #2 RAG selector, #9 unmatched routes, #10 verification wording).
const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");

const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");
const rust = (f) => fs.readFileSync("rust/crates/fw-daemon/src/" + f, "utf8");
const httpRs = [
  rust("http.rs"),
  rust("http/resource_lookup.rs"),
  rust("http/method_policy.rs"),
  rust("http/route_pipeline.rs"),
  rust("http/interaction_routes.rs"),
  rust("http/live_rag_routes.rs"),
  rust("http/prompt_routes.rs"),
  rust("http/web_delivery.rs"),
  rust("http/workspace_routes.rs"),
].join("\n");
// modular_choices.rs re-exports its submodules; the RAG enum lives in rag_config.rs.
const ragRs = rust("rag_config.rs");
const modular = [rust("modular_choices.rs"), ragRs, rust("modular_choices/api.rs")].join("\n");

function between(start, end, from = 0) {
  const a = html.indexOf(start, from);
  assert.notEqual(a, -1, "missing start marker: " + start);
  const b = html.indexOf(end, a + start.length);
  assert.notEqual(b, -1, "missing end marker: " + end);
  return html.slice(a, b);
}
const flush = () => new Promise((resolve) => setImmediate(resolve));
const jsonRes = (status, body) => ({ ok: status >= 200 && status < 300, status, json: async () => body, text: async () => JSON.stringify(body) });

test("every dashboard <script> parses", () => {
  let count = 0;
  for (const [, attrs, source] of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
    if (/json|importmap/.test(attrs)) continue;
    const asset = attrs.match(/\bsrc="\/?(assets\/[\w/-]+\.js)"/);
    new vm.Script(asset ? fs.readFileSync("web/" + asset[1], "utf8") : source);
    count++;
  }
  assert.ok(count > 5);
});

test("default overview registers synchronously and loads the live route only on a cache miss", async () => {
  const filename = require.resolve("../web/assets/default_overview.js");
  const calls = [];
  const window = { liveData: { thinking_traces: [] }, setTimeout() {} };
  let refresh;
  vm.runInNewContext(fs.readFileSync(filename, "utf8"), {
    window,
    document: {
      documentElement: { getAttribute: () => "default" },
      getElementById: () => null, querySelector: () => null, querySelectorAll: () => [], addEventListener() {},
    },
    MutationObserver: class { observe() {} },
    fwVisibleInterval(fn) { refresh = fn; },
    fetch(url, options) { calls.push([url, options.cache]); return jsonRes(200, { thinking_traces: [] }); },
  }, { filename, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER });
  assert.equal(typeof refresh, "function");
  await refresh();
  assert.deepEqual(calls, []);
  window.liveData = null;
  await refresh();
  assert.deepEqual(calls, [["/v1/live", "no-store"]]);
});

// ───────────── Gap #1: Engine settings never claim "Applied" on rejection ─────────────
const toggleSrc = between("  async function postToggles(update) {\n    if (FWX_DEMO)", "  function queueToggles");
function runToggles(fetchImpl) {
  const ctx = { FWX_DEMO: false, fetch: fetchImpl, JSON, String };
  return vm.runInNewContext(toggleSrc + "\npostToggles", ctx);
}

test("postToggles surfaces the daemon's rejection code and never reports ok on a 4xx", async () => {
  const post = runToggles(async () => jsonRes(400, { error: { code: "invalid_request" } }));
  const r = await post({ engine_settings: { controls: {} } });
  assert.equal(r.ok, false);
  assert.match(r.error, /HTTP 400 invalid_request/);
});

test("postToggles requires 2xx and ok:true; offline and malformed answers are failures", async () => {
  assert.equal((await runToggles(async () => jsonRes(200, { ok: true, toggles: {} }))({})).ok, true);
  assert.equal((await runToggles(async () => jsonRes(200, {}))({})).ok, false);
  assert.equal((await runToggles(async () => jsonRes(200, { ok: "yes" }))({})).ok, false);
  assert.equal((await runToggles(async () => ({ ok: true, status: 200, json: async () => { throw new Error("x"); } }))({})).ok, false);
  const offline = await runToggles(async () => { throw new Error("net"); })({});
  assert.deepEqual([offline.ok, offline.error], [false, "offline"]);
});

test("engine Apply only shows Applied after the daemon accepted, and stays dirty otherwise", () => {
  const handler = between('applyBtn.addEventListener("click", async () => {', 'resetBtn.addEventListener("click"');
  assert.match(handler, /Routing rules not saved: daemon rejected/);
  const reject = handler.indexOf("if (!r.ok) {");
  assert.ok(reject > 0, "rejection branch missing");
  const rejectBranch = handler.slice(reject, handler.indexOf("return;", reject) + 7);
  assert.match(rejectBranch, /Not applied/);
  assert.doesNotMatch(rejectBranch, /Applied \"|baseline = now|touched\.clear|onApplied|store\.set/);
  const tail = handler.slice(handler.indexOf("return;", reject));
  assert.match(tail, /store\.set\(KEYS\.engine/);
  assert.match(tail, /baseline = now/);
  assert.match(tail, /✓ Applied/);
  assert.doesNotMatch(handler, /saved locally|Applied \(local\)|demo \(saved on this device\)/);
  assert.equal((handler.match(/✓ Applied/g) || []).length, 1);
});

test("Engine blocks invalid disk input and allows a corrected value", async () => {
  const h = engineHarness();
  await h.hydrate({});
  h.disk.reportValidity = () => Number.isInteger(+h.disk.value) && +h.disk.value >= 5 && +h.disk.value <= 500;
  for (const value of ["3", "25.5", "70000"]) {
    h.disk.edit(value);
    h.ap.click();
    await flush();
    assert.equal(h.posts.length, 0);
    assert.equal(h.ap.disabled, false);
  }
  h.disk.edit("50");
  h.ap.click();
  await flush();
  assert.equal(h.posts[0].engine_settings.disk_free_gb, 50);
});

test("Engine prefill and Apply exclude sample hosts, unrelated forms and routing defaults", () => {
  const field = { value: "" }, window = {};
  const state = {proEnv:{tailscale:{hosts:""}}};
  const ctx = vm.createContext({TextEncoder, window, state, document:{}, $: id => id === "settingsTailscaleHostsInput" ? field : null});
  vm.runInContext(between("  function cleanTailnetHosts", "  function cloneProEnv") +
    between("  function renderLiveTailscaleStatus", "  async function fetchLiveTailscaleStatus"), ctx);
  ctx.renderLiveTailscaleStatus({available:true, self_dns_name:"pc.tail.ts.net."});
  assert.equal(field.value, "pc.tail.ts.net");
  field.value = "lab, workstation.example.com, linux-ci.example.com";
  ctx.renderLiveTailscaleStatus({available:true, self_host:"other"});
  const now = {"#settingsTailscaleHostsInput":field.value, "#settingsDiskGateInput":"50",
    "#settingsTailscaleToggle":true, "#settingsPhoneBridgeToggle":false, "#password":"private"};
  window.fwUxW2 = {collectEngine: () => ({engine_settings: { parallel_streams:null,
    slot_refill: {enabled:false,min_active_streams:4}}, limits:{max_open_prs:5}, routing_rules:[{}]})};
  ctx.snapshot = () => now;
  const payload = vm.runInContext("(() => {" + between("      const now = snapshot(), w2", "      applyBtn.disabled = true;") + "return payload; })()", ctx);
  assert.deepEqual(JSON.parse(JSON.stringify(payload)), {engine_settings:{disk_free_gb:50,
    tailscale_hosts:"lab", tailscale_enabled:true, phone_https_bridge:false,
    limits:{max_open_prs:5}, parallel_streams:null, slot_refill:{enabled:false,min_active_streams:4}}});
});

// Exercise the real editor, Engine bar and Safety proxy with a delayed daemon and in-memory storage.
function engineHarness(data = new Map(), reply = null) {
  const ids = {}, $ = id => ids[id], posts = [], pending = Promise.withResolvers();
  class Control {
    constructor(id, parent) {
      this.value = ""; this.children = []; this.events = {}; this.dataset = {}; this.style = {};
      this.classList = { add() {} };
      if (id) this.id = id;
      if (parent) parent.appendChild(this);
    }
    set id(id) { this.key = id; ids[id] = this; }
    get id() { return this.key; }
    set innerHTML(markup) {
      for (const [tag, id] of markup.matchAll(/<[^>]*\bid="([^"]+)"[^>]*>/g)) {
        const el = new Control(id, this);
        for (const [, k, v] of tag.matchAll(/\b(role|aria-checked|value)="([^"]*)"/g)) el.setAttribute(k, v);
        el.disabled = /\bdisabled\b/.test(tag);
      }
    }
    appendChild(el) { el.parentElement = this; this.children.push(el); }
    append(...els) { els.forEach(el => this.appendChild(el)); }
    replaceChildren() { this.children = []; }
    contains(el) { return !!el && (el === this || this.contains(el.parentElement)); }
    querySelectorAll(sel) {
      const selectors = sel.split(/,\s*/);
      return Object.values(ids).filter(el => this.contains(el) && (selectors.includes("#" + el.id) ||
        (selectors.includes("#fwxLimitsGroup input") && el.parentElement?.id === "fwxLimitsGroup")));
    }
    matches(sel) { return sel === '[role="switch"]' && this.role === "switch"; }
    focus() { document.activeElement = this; }
    setAttribute(k, v) { this[k] = v; }
    getAttribute(k) { return this[k]; }
    removeAttribute(k) { delete this[k]; }
    addEventListener(type, fn) { (this.events[type] ??= []).push(fn); }
    dispatchEvent(event) {
      const path = [this];
      if (event.bubbles) while (path.at(-1).parentElement) path.push(path.at(-1).parentElement);
      for (const el of path) for (const fn of el.events[event.type] || []) fn({target:this, detail:event.detail});
    }
    click() { if (!this.disabled) this.dispatchEvent(new Event("click", {bubbles:true})); }
    edit(value) { this.value = value; this.dispatchEvent(new Event("input", {bubbles:true})); }
  }
  const document = new Control(), page = new Control("settingsPageEngine", document);
  document.createElement = document.createDocumentFragment = () => new Control();
  document.getElementById = $;
  const host = new Control("settingsTailscaleHostsInput", page);
  const disk = new Control("settingsDiskGateInput", page);
  for (const id of ["settingsTailscaleToggle", "settingsPhoneBridgeToggle"]) new Control(id, page).role = "switch";
  new Control("fwW4SafetyCols", document);
  const localStorage = {getItem:key => data.get(key), setItem:(key,value) => data.set(key,value)};
  const window = {localStorage}, state = {};
  const ctx = vm.createContext({TextEncoder, document, $, state, window, localStorage, Event, CustomEvent, setTimeout, clearTimeout,
    PRO_ENV_STORAGE_KEY:"env", PRO_HOOK_DEFS:[], PRO_COMPUTE_FLEET_DEFS:[], safe:fn=>fn(),
    fetch:async (_, opts) => {
      if (opts.method !== "POST") return pending.promise;
      posts.push(JSON.parse(opts.body));
      return reply ?? jsonRes(200, {ok:true, toggles:posts.at(-1)});
    }});
  vm.runInContext(between("  function createDefaultProEnv()", "  function normalizeAgentCount") +
    between("  function countActiveProHooks", "  function buildGranularHooksHtml") +
    between("  function renderProEnvSettings(", "  function validateCoreEndpoint") +
    between("  function renderLiveTailscaleStatus", "  async function fetchLiveTailscaleStatus") +
    between("    const syncSettingsGateToOb =", '    if ($("uthOpenCoreBtn")) {') +
    "state.proEnv = createDefaultProEnv(); loadProEnv(); renderProEnvSettings();", ctx);
  vm.runInContext("(() => {" + between("  const FWX_W2_DEMO =", "  function initTokenEconomics") +
    between("  function toast(", "  /* ---------- (3) Stage", html.indexOf("  const FWX_W2_DEMO =")) +
    between("  let rules = DEFAULT_RULES", "  /* ---------- (4) Orbis flowchart") +
    "window.fwUxW2 = {collectEngine, onApplied, config:CFG}; initEngine(); })()", ctx);
  const ux5 = html.indexOf('<script id="fwUx5Script">');
  vm.runInContext("(() => {" + between("  const FWX_DEMO =", "  function queueToggles", ux5) +
    between("  function initEngine()", "  function init()", ux5) + "initEngine(); })()", ctx);
  const ap = new Control(), rs = new Control();
  Object.assign(ctx, {ap, rs, bar:new Control(), st:new Control(), CFG:{flashMs:0}});
  vm.runInContext(between('    rs.addEventListener("click", () => { const b = $("fwxEngineReset")', "    btns.append(rs, ap)") +
    between('    moveGroups();\n    document.addEventListener("fw:engine-dirty"', "\n  }\n  function moveGroups()") +
    between("  function moveGroups()", "  async function initPacing()"), ctx);
  return {ap, rs, host, disk, posts, data, state, $, name:() => $("fwxRoutingList").children[0].children[0].children[0],
    render:() => ctx.renderProEnvSettings(),
    poll:() => ctx.renderLiveTailscaleStatus({available:true, self_dns_name:"pc.tail.ts.net."}),
    hydrate:async (toggles, status = 200) => { pending.resolve(jsonRes(status, {toggles})); await flush(); }};
}

function serverEngine(disk = 10) {
  return {engine_settings:{disk_free_gb:disk, tailscale_hosts:"server", tailscale_enabled:true, phone_https_bridge:false,
    parallel_streams:6, slot_refill:{enabled:true, min_active_streams:3, max_active_streams:8, max_ram_pct:72}, limits:{max_open_prs:7}}};
}

test("disk-only Apply waits for saved streams, hosts and phone bridge before posting", async () => {
  const h = engineHarness();
  const saved = serverEngine();
  saved.engine_settings.limits = {max_concurrent_agents:8, max_open_prs:7, max_backlog_items:12};
  h.disk.edit("50");
  h.ap.click();
  await flush();
  assert.deepEqual(h.posts, []);
  assert.equal(h.ap.disabled, true);
  await h.hydrate(saved);
  assert.equal(h.ap.disabled, false);
  h.ap.click();
  await flush();
  assert.deepEqual(h.posts, [{engine_settings:{...saved.engine_settings, disk_free_gb:50}}]);
  h.render();
  assert.equal(h.disk.value, "50");
  assert.equal(h.state.proEnv.gates.diskFreeGateGb, 50);
  assert.equal(h.ap.disabled, true);
});

test("Engine refill limits hydrate, reject invalid drafts and save a cleared cap", async () => {
  const h = engineHarness();
  await h.hydrate(serverEngine());
  const max = h.$("fwxMaxStreams"), ram = h.$("fwxMaxRamPct");
  assert.equal(max.value, "8");
  assert.equal(ram.value, "72");
  for (const [streams, pct] of [["2", "72"], ["4", "96"], ["", "9"], ["3.5", "80"]]) {
    max.edit(streams);
    ram.edit(pct);
    h.ap.click();
    await flush();
    assert.deepEqual(h.posts, []);
  }
  h.rs.click();
  assert.equal(max.value, "8");
  assert.equal(ram.value, "72");
  max.edit("");
  ram.edit("85");
  h.ap.click();
  await flush();
  assert.deepEqual(h.posts[0].engine_settings.slot_refill, {
    enabled:true, min_active_streams:3, max_active_streams:null, max_ram_pct:85
  });
});

test("the burn stream floor stays unset until edited, saves, clears and cannot exceed the cap", async () => {
  const h = engineHarness();
  await h.hydrate(serverEngine());
  const burn = h.$("fwxBurnStreams");
  assert.equal(burn.value, "");
  for (const bad of ["0", "1.5", "9"]) {
    burn.edit(bad);
    h.ap.click();
    await flush();
    assert.deepEqual(h.posts, [], bad);
  }
  for (const [value, sent] of [["4", 4], ["", null]]) {
    burn.edit(value);
    h.ap.click();
    await flush();
    assert.equal(h.posts.at(-1).engine_settings.slot_refill.burn_min_streams, sent);
  }
  const saved = serverEngine();
  saved.engine_settings.slot_refill.burn_min_streams = 3;
  const next = engineHarness();
  await next.hydrate(saved);
  assert.equal(next.$("fwxBurnStreams").value, "3");
});

test("the launch gap stays unset until edited, survives other saves and is bounded", async () => {
  const h = engineHarness();
  await h.hydrate(serverEngine());
  const gap = h.$("fwxPrefixStagger");
  assert.equal(gap.value, "");
  for (const bad of ["-1", "1.5", "30001"]) {
    gap.edit(bad);
    h.ap.click();
    await flush();
    assert.deepEqual(h.posts, [], bad);
  }
  for (const [value, sent] of [["5000", 5000], ["0", 0], ["", null]]) {
    gap.edit(value);
    h.ap.click();
    await flush();
    assert.equal(h.posts.at(-1).engine_settings.prefix_stagger_ms, sent);
  }
  const saved = serverEngine();
  saved.engine_settings.prefix_stagger_ms = 4000;
  const next = engineHarness();
  await next.hydrate(saved);
  assert.equal(next.$("fwxPrefixStagger").value, "4000");
  next.disk.edit("50");
  next.ap.click();
  await flush();
  assert.equal(next.posts[0].engine_settings.prefix_stagger_ms, 4000);
});

test("unrelated Engine saves preserve legacy refill policy inheritance", async () => {
  const h = engineHarness();
  const saved = serverEngine();
  saved.engine_settings.slot_refill = {enabled:true, min_active_streams:3};
  await h.hydrate(saved);
  h.disk.edit("50");
  h.ap.click();
  await flush();
  assert.deepEqual(h.posts[0].engine_settings.slot_refill, saved.engine_settings.slot_refill);
});

test("a failed settings load keeps Engine and routing writes blocked", async () => {
  const h = engineHarness();
  h.disk.edit("50");
  await h.hydrate(null, 503);
  assert.equal(h.ap.disabled, true);
  assert.match(h.$("fwxEngineStatus").textContent, /Could not load/);
  h.$("fwxEngineApply").dispatchEvent(new Event("click"));
  await flush();
  assert.deepEqual(h.posts, []);
  h.rs.click();
  h.name().edit("Offline route");
  h.ap.click();
  await flush();
  assert.equal(engineHarness(h.data).name().value, "Code review");
  assert.deepEqual(h.posts, []);
});

test("a pending routing edit leaves server hydration intact and Apply saves only rules", async () => {
  const h = engineHarness();
  h.name().edit("Private route");
  await h.hydrate(serverEngine());
  assert.equal(h.disk.value, "10");
  assert.equal(h.host.value, "server");
  assert.equal(h.$("fwxLimitPrs").value, "7");
  assert.equal(h.$("fwxMinStreams").value, "3");
  assert.equal(h.name().value, "Private route");
  assert.equal(h.ap.disabled, false);
  h.ap.click();
  await flush();
  assert.deepEqual(h.posts.map(p => Object.keys(p)), [["auto_routing_rules"]]);
  assert.equal(h.posts[0].auto_routing_rules[0].name, "Private route");
  assert.equal(h.ap.disabled, true);
  assert.equal(engineHarness(h.data).name().value, "Code review");
  h.host.edit("new");
  h.ap.click();
  await flush();
  assert.deepEqual(h.posts.slice(1), [{engine_settings:{...serverEngine().engine_settings, tailscale_hosts:"new",
    limits:{max_concurrent_agents:null, max_open_prs:7, max_backlog_items:null}}}]);
});

test("Reset restores Auto through disk change and the next routing Apply sends only rules", async () => {
  const h = engineHarness();
  await h.hydrate(serverEngine(null));
  assert.equal(h.disk.value, "");
  h.disk.edit("50");
  h.disk.dispatchEvent(new Event("change", {bubbles:true}));
  assert.equal(h.state.proEnv.gates.diskFreeGateGb, 50);
  h.rs.click();
  h.render();
  assert.equal(h.disk.value, "");
  assert.equal(h.state.proEnv.gates.diskFreeGateGb, "auto");
  assert.equal(h.ap.disabled, true);
  h.name().edit("Local only");
  h.ap.click();
  await flush();
  assert.deepEqual(h.posts.map(p => Object.keys(p)), [["auto_routing_rules"]]);
  assert.equal(h.posts[0].auto_routing_rules[0].name, "Local only");
  assert.equal(h.ap.disabled, true);
});

test("initial hydration preserves drafts and Reset restores the actual server preferences", async () => {
  const h = engineHarness();
  h.poll();
  h.host.edit("");
  h.disk.edit("50");
  h.$("fwxMinStreams").edit("8");
  await h.hydrate(serverEngine());
  h.poll();
  assert.equal(h.host.value, "");
  assert.equal(h.disk.value, "50");
  assert.equal(h.$("fwxMinStreams").value, "8");
  assert.equal(h.$("fwxLimitStreams").value, "6");
  assert.equal(h.ap.disabled, false);
  h.rs.click();
  assert.equal(h.disk.value, "10");
  assert.equal(h.host.value, "server");
  assert.equal(h.$("fwxMinStreams").value, "3");
  assert.equal(h.ap.disabled, true);
});

test("a late GET cannot turn an invalid disk draft into a valid submission", async () => {
  const h = engineHarness();
  h.disk.reportValidity = () => +h.disk.value >= 5;
  h.disk.edit("3");
  await h.hydrate(serverEngine());
  assert.equal(h.disk.value, "3");
  h.ap.click();
  await flush();
  assert.deepEqual(h.posts, []);
  h.rs.click();
  assert.equal(h.disk.value, "10");
});

test("a rejected Apply keeps the hydrated Reset baseline", async () => {
  const reply = Promise.withResolvers(), h = engineHarness(new Map(), reply.promise);
  h.disk.edit("50");
  await h.hydrate(serverEngine());
  h.ap.click();
  reply.resolve(jsonRes(400, {error:{code:"invalid_request"}}));
  await flush();
  assert.equal(h.disk.value, "50");
  assert.match(h.$("fwxEngineStatus").textContent, /Not applied/);
  assert.equal(h.host.value, "server");
  assert.equal(h.ap.disabled, false);
  h.rs.click();
  assert.equal(h.disk.value, "10");
  assert.equal(h.ap.disabled, true);
});

test("a successful Apply after hydration leaves the submitted revision and newer draft intact", async () => {
  const reply = Promise.withResolvers(), h = engineHarness(new Map(), reply.promise);
  h.disk.edit("50");
  await h.hydrate(serverEngine());
  h.ap.click();
  h.disk.edit("60");
  reply.resolve(jsonRes(200, {ok:true}));
  await flush();
  assert.equal(h.disk.value, "60");
  assert.equal(h.ap.disabled, false);
  h.rs.click();
  assert.equal(h.disk.value, "50");
  assert.equal(h.ap.disabled, true);
});

test("a pending finite limit stays paired with its switch through hydration and Reset", async () => {
  const h = engineHarness();
  const limit = h.$("fwxLimitPrs"), unlimited = h.$("fwxLimitPrsUnl");
  unlimited.click();
  limit.edit("9");
  await h.hydrate(serverEngine());
  assert.equal(limit.value, "9");
  assert.equal(limit.disabled, false);
  assert.equal(h.disk.value, "10");
  h.rs.click();
  assert.equal(limit.value, "7");
  assert.equal(unlimited.getAttribute("aria-checked"), "false");
  assert.equal(h.ap.disabled, true);
});

test("Engine rejects oversized UTF-8 host lists without cutting off names", async () => {
  const h = engineHarness();
  await h.hydrate({});
  const exact = "\u00e9".repeat(120);
  for (const value of [exact + "a", "a".repeat(241)]) {
    h.host.edit(value);
    h.ap.click();
    await flush();
    assert.equal(h.posts.length, 0);
    assert.equal(h.host.value, value);
    assert.equal(h.ap.disabled, false);
  }
  h.host.edit(exact);
  h.ap.click();
  await flush();
  assert.equal(h.posts[0].engine_settings.tailscale_hosts, exact);
});

test("Pro routing edits reset, save to the daemon and hydrate from it on reload", async () => {
  const h = engineHarness();
  await h.hydrate({});
  assert.match(h.$("fwxRoutingCount").textContent, /not saved/);
  const original = h.name().value;
  h.name().edit("Private route");
  assert.equal(h.ap.disabled, false);
  h.rs.click();
  assert.equal(h.name().value, original);
  assert.equal(h.ap.disabled, true);
  h.name().edit("Private route");
  h.ap.click();
  await flush();
  assert.equal(h.posts.length, 1);
  assert.deepEqual(Object.keys(h.posts[0]), ["auto_routing_rules"]);
  assert.equal(h.posts[0].auto_routing_rules[0].name, "Private route");
  assert.equal(h.ap.disabled, true);
  assert.match(h.$("fwxRoutingCount").textContent, /daemon/);
  assert.doesNotMatch(JSON.stringify([...h.data.values()]), /Private route|routing_rules/);
  const tier = {id:"standard", label:"Standard", match_keywords:[], tier:"standard", model:"auto", effort:"medium", enabled:true};
  const reload = engineHarness(h.data);
  await reload.hydrate({auto_routing_rules:[tier, ...h.posts[0].auto_routing_rules]});
  assert.equal(reload.name().value, "Private route");
  assert.equal(reload.ap.disabled, true);
});

test("Pro routing rejects invalid drafts before posting", async () => {
  const h = engineHarness();
  await h.hydrate({});
  h.name().edit("   ");
  h.ap.click();
  await flush();
  assert.deepEqual(h.posts, []);
  assert.equal(h.ap.disabled, false);
});

test("a MagicDNS clear survives blur, polling, Apply and reload, mixed saves send rules only as auto_routing_rules", async () => {
  const h = engineHarness();
  h.poll();
  assert.equal(h.host.value, "pc.tail.ts.net");
  assert.equal(h.ap.disabled, true);
  h.host.edit("");
  h.poll();
  assert.equal(h.host.value, "");
  h.name().edit("Private route");
  await h.hydrate({engine_settings:{tailscale_hosts:"old"}});
  h.ap.click();
  await flush();
  assert.equal(h.posts.length, 1);
  assert.equal(h.posts[0].engine_settings.tailscale_hosts, "");
  assert.doesNotMatch(JSON.stringify(h.posts[0].engine_settings), /Private route|routing_rules/);
  assert.equal(h.posts[0].auto_routing_rules[0].name, "Private route");
  h.poll();
  assert.equal(h.host.value, "");
  const reload = engineHarness(h.data);
  await reload.hydrate({engine_settings:h.posts[0].engine_settings, auto_routing_rules:h.posts[0].auto_routing_rules});
  reload.poll();
  assert.equal(reload.host.value, "");
  assert.equal(reload.name().value, "Private route");
});

test("a delayed initial response cannot replace an edit before the next timer tick", async () => {
  const h = engineHarness();
  h.host.edit("my-lab");
  await h.hydrate({engine_settings:{tailscale_hosts:"old"}});
  assert.equal(h.host.value, "my-lab");
  assert.equal(h.state.proEnv.tailscale.hosts, "my-lab");
  assert.equal(h.ap.disabled, false);
});

test("a rerender preserves a draft, and normalized hosts are clean after Apply", async () => {
  const h = engineHarness();
  await h.hydrate({engine_settings:{tailscale_hosts:"prior"}});
  assert.equal(h.host.value, "prior");
  assert.equal(h.ap.disabled, true);
  h.host.edit("first,second");
  h.render();
  assert.equal(h.host.value, "first,second");
  h.ap.click();
  await flush();
  assert.equal(h.posts[0].engine_settings.tailscale_hosts, "first, second");
  assert.equal(h.ap.disabled, true);
});

test("mixed Apply saves only the submitted revision while newer edits remain pending", async () => {
  const reply = Promise.withResolvers();
  const h = engineHarness(new Map(), reply.promise);
  await h.hydrate({});
  h.name().edit("At submission");
  h.host.edit("first");
  h.ap.click();
  h.name().edit("Newer draft");
  h.host.edit("");
  reply.resolve(jsonRes(200, {ok:true, toggles:h.posts[0]}));
  await flush();
  h.poll();
  assert.equal(h.host.value, "");
  assert.equal(h.name().value, "Newer draft");
  assert.equal(h.ap.disabled, false);
  assert.equal(h.posts.length, 1);
  assert.equal(h.posts[0].auto_routing_rules[0].name, "At submission");
  assert.equal(h.posts[0].engine_settings.tailscale_hosts, "first");
  h.rs.click();
  assert.equal(h.name().value, "At submission");
  assert.equal(h.host.value, "first");
});

test("a successful HTTP response without a routing echo keeps the draft pending", async () => {
  const h = engineHarness(new Map(), jsonRes(200, {ok:true}));
  await h.hydrate({});
  h.name().edit("Unverified");
  h.ap.click();
  await flush();
  assert.equal(h.posts.length, 1);
  assert.equal(h.ap.disabled, false);
  assert.equal(h.name().value, "Unverified");
  assert.match(h.$("fwxRoutingCount").textContent, /not saved/);
});

test("failed saves keep Safety and routing edits pending", async () => {
  const data = new Map();
  const h = engineHarness(data, jsonRes(400, {error:{code:"invalid_request"}}));
  await h.hydrate({});
  h.name().edit("Pending");
  h.host.edit("lab");
  h.ap.click();
  await flush();
  assert.equal(h.ap.disabled, false);
  assert.equal(data.has("fw_engine_w2_v1"), false);
  h.host.edit("");
  data.set = () => { throw new Error("quota"); };
  h.ap.click();
  await flush();
  assert.equal(h.ap.disabled, false);
  assert.deepEqual(h.posts.map(p => Object.keys(p)), [["engine_settings", "auto_routing_rules"], ["auto_routing_rules"]]);
  assert.equal(data.has("fw_engine_w2_v1"), false);
});

test("Orbit reports configured, disabled, overlay only and unavailable guard states", () => {
  const source = between("  const SAFETY_TO_HOOK_KEY =", "  function renderGuardSettings()") +
    between("      const guards = guardModules(hooks), knownGuards =", "      const runLen =");
  for (const [available, enabled, status, selected = true] of [[true,true,"CONFIGURED ON"], [true,true,"NONE SELECTED",false], [true,false,"OFF"],
    [true,null,"SETTINGS"], [false,null,"UNKNOWN"]]) {
    let reading;
    vm.runInNewContext(source, {hooks:{available, enabled, modules:[{key:"guard_commands",enabled:selected}]},
      setN: (_, data) => reading = data});
    assert.equal(reading.status, status);
    assert.equal(reading.isUnknown, !available);
    assert.match(reading.desc, /Enforcement unverified/);
  }
});

// ───────────── Gap #2: RAG selector aligns with /v1/rag/engine ─────────────
const rustRagIds = [...ragRs.slice(ragRs.indexOf("pub const fn as_id"), ragRs.indexOf("pub fn from_id")).matchAll(/Self::\w+ => "([a-z0-9_]+)",/g)].map((m) => m[1]);

test("RAG engine ids in the web UI are exactly the daemon's RagEngineType ids", () => {
  assert.deepEqual([...rustRagIds].sort(), ["binary_compact_1bit", "external_http", "fts5_keyword_only", "hybrid", "hybrid_bge_small", "off", "tree_index"]);
  const grid = [...html.matchAll(/data-rag-engine="([^"]+)"/g)].map((m) => m[1]);
  const select = [...between('id="fwEngineRagEngineSelect"', "</select>").matchAll(/<option value="([^"]+)"/g)].map((m) => m[1]);
  const labels = [...between("const RAG_ENGINE_LABELS = {", "};").matchAll(/^\s*(\w+):/gm)].map((m) => m[1]);
  for (const ids of [grid, select, labels]) assert.deepEqual([...ids].sort(), [...rustRagIds].sort());
  assert.doesNotMatch(html, /hybrid_fts5_bge|binary_1bit_compact|custom_http|custom_url/);
});

test("RAG controls default to SQLite and enable all implemented engines", () => {
  assert.match(html, /<option value="fts5_keyword_only" selected>FTS5 Keyword-Only \(Default\)/);
  for (const id of ["hybrid_bge_small", "binary_compact_1bit", "external_http"]) {
    assert.ok(html.includes('data-rag-engine="' + id + '"'), id + " missing from grid");
    assert.ok(!html.includes('data-rag-engine="' + id + '" disabled>'), id + " must be enabled in grid");
    assert.ok(html.includes('<option value="' + id + '">'), id + " must be enabled in select");
  }
});

test("a saved disabled/unknown engine warns on both panels and can be replaced with SQLite", async () => {
  const els = {};
  const calls = [];
  const src = between("  const RAG_ENGINE_LABELS = {", "  if (ragApplyBtn) {");
  const el = id => els[id] ||= { addEventListener() {} };
  const select = el("fwEngineRagEngineSelect");
  select.options = [{ value: "legacy_removed", disabled: true }, { value: "fts5_keyword_only", disabled: false }];
  const ctx = {
    document: { getElementById: id => id === "fwRagEngineGrid" ? null : el(id) },
    apiJsonLive: async () => ({ ok: true, data: { engine: "legacy_removed" } }),
    apiJson: async (path, opts) => {
      const payload = JSON.parse(opts.body);
      calls.push([path, payload]);
      return { ok: true, data: { ok: true, ...payload } };
    },
    setStatus: (node, text, tone) => Object.assign(node, { text, tone }),
    toast() {}
  };
  const { load, apply } = vm.runInNewContext(src + "\n({load: fetchRagEngine, apply: applyRagEngine})", ctx);
  await load();
  for (const prefix of ["fwRagEngine", "fwEngineRag"]) {
    assert.equal(el(prefix + "ApplyBtn").disabled, true);
    assert.match(el(prefix + "ActiveTag").className, /amber/);
    assert.equal(el(prefix + "Status").tone, "is-warn");
  }
  await apply("legacy_removed");
  assert.equal(calls.length, 0);
  await apply("fts5_keyword_only");
  assert.deepEqual(calls, [["/v1/rag/engine", { engine: "fts5_keyword_only" }]]);
  for (const prefix of ["fwRagEngine", "fwEngineRag"]) {
    assert.equal(el(prefix + "ApplyBtn").disabled, false);
    assert.match(el(prefix + "ActiveTag").className, / ok/);
    assert.equal(el(prefix + "Status").tone, "is-ok");
  }
});

test("RAG request body uses the daemon's field names (engine, external_url, adapter, bge_model_dir)", () => {
  assert.match(modular, /pub struct RagEngineUpdate \{\s*pub engine: String,\s*#\[serde\(default\)\]\s*pub external_url: Option<String>,/);
  const src = between("  let ragSaving = false;", "  function ensureRagConfigInputs(") +
    between("  function hydrateRagEngineFields(", "  var ragEngineLive = false;") +
    between("  async function applyRagEngine(", "  if (ragEngineGrid) {");
  const run = async (choice, fields, reply) => {
    const sent = [];
    const status = [];
    const ctx = {
      selectedRagEngine: null, activeRagEngine: null, syncRagEngineControls() {}, setStatus: (_el, msg, tone) => status.push([msg, tone]),
      ragApplyBtn: { disabled: false }, engRagApplyBtn: { disabled: false }, ragStatus: {}, engRagStatus: {}, engRagSelect: null,
      ragCustomUrl: { value: fields.url || "" }, engRagCustomUrl: { value: fields.url || "" },
      ragExternalAdapter: { value: fields.adapter || "" }, engRagExternalAdapter: { value: fields.adapter || "" },
      ragExternalCollection: { value: fields.collection || "" }, engRagExternalCollection: { value: fields.collection || "" },
      ragExternalApiKeyEnv: { value: fields.apiKeyEnv || "" }, engRagExternalApiKeyEnv: { value: fields.apiKeyEnv || "" },
      ragExternalTimeoutMs: { value: fields.timeoutMs ?? "" }, engRagExternalTimeoutMs: { value: fields.timeoutMs ?? "" },
      ragBgeModelDir: { value: fields.bgeDir || "" }, engRagBgeModelDir: { value: fields.bgeDir || "" },
      ragBgeBadge: null, ragBgeStatusHint: null,
      RAG_ENGINE_LABELS: { hybrid_bge_small: "H", binary_compact_1bit: "B", external_http: "E", off: "Off" }, toast() {}, JSON, String, Number,
      apiJson: async (path, opts) => { sent.push([path, JSON.parse(opts.body)]); return reply; }
    };
    const fn = vm.runInNewContext(src + "\napplyRagEngine", ctx);
    await fn(choice, false);
    return { sent, status, ctx };
  };
  return (async () => {
    let r = await run(
      "external_http",
      { url: " http://127.0.0.1:6333 ", adapter: "qdrant", collection: "orbis", timeoutMs: "2500" },
      { ok: true, status: 200, data: { ok: true, engine: "external_http", external_url: "http://127.0.0.1:6333" } }
    );
    assert.deepEqual(r.sent, [["/v1/rag/engine", {
      engine: "external_http", external_url: "http://127.0.0.1:6333",
      external_adapter: "qdrant", external_collection: "orbis", external_timeout_ms: 2500
    }]]);
    assert.equal(r.ctx.activeRagEngine, "external_http");
    assert.equal(r.status.at(-1)[1], "is-ok");

    r = await run("hybrid_bge_small", { bgeDir: "/opt/bge" }, { ok: true, status: 200, data: { ok: true, engine: "hybrid_bge_small" } });
    assert.deepEqual(r.sent[0][1], { engine: "hybrid_bge_small", bge_model_dir: "/opt/bge" });

    r = await run("external_http", { url: "" }, { ok: false, status: 400, data: { error: { code: "external_url_required" } } });
    assert.equal(r.ctx.activeRagEngine, null);
    assert.equal(r.status.at(-1)[0], "Apply failed: external_url_required");
    assert.equal(r.status.at(-1)[1], "is-err");

    r = await run("off", {}, { ok: true, status: 200, data: { engine: "weird" } });
    assert.equal(r.ctx.activeRagEngine, null, "an unrecognised 200 body is not a success");
    assert.equal(r.status.at(-1)[1], "is-err");
  })();
});

test("RAG GET reads the daemon's external_url field", () => {
  assert.match(modular, /"external_url": config\.external_url,/);
  assert.match(between("  function hydrateRagEngineFields(", "  async function applyRagEngine("), /data\.external_url/);
});

// ───────────── Gap #9: no web action targets an unmatched daemon route ─────────────
test("removed unmatched targets stay removed and the delegate list uses the real route", () => {
  assert.doesNotMatch(html, /\/api\/providers\/install|\/api\/t3-schedules|\/api\/delegates/);
  assert.match(httpRs, /"\/v1\/delegates" => Some\(Resource::Delegates\)/);
  assert.match(between("async function refreshOrchSubagentStrip()", "]);"), /fwPanelRead\(DELEGATE_LIST_URL\)/);
  for (const dead of ["/api/providers/install", "/api/t3-schedules", "/api/delegates"]) assert.ok(!httpRs.includes('"' + dead), dead + " has no daemon route; the web must not call it");
});

test("provider update/install opens the manual script instead of probing a missing route", () => {
  const handler = between("installBtn.addEventListener(", "copyCmdBtn.addEventListener(");
  assert.match(handler, /openScriptModal\(r\.provider, plat, installBtn\)/);
  assert.doesNotMatch(handler, /fetch\(|installStatus/);
});

test("T3 scheduled tasks are read-only: no write controls or requests are offered", async () => {
  const t3 = between("  const T3S = {", "  function t3SchedLabel");
  assert.match(t3, /writable: false/);
  const call = between("  async function t3Call()", "\n", html.indexOf("  async function t3Call()"));
  await assert.rejects(vm.runInNewContext("(" + call.replace(/^\s*async function t3Call/, "async function") + ")", { T3S: { roNote: "ro" }, Error })(), /ro/);
  assert.match(between("      if (id && T3S.writable", "const sw"), /T3S\.writable/);
  assert.match(between("    } else if (!isFw && !T3S.writable) {", "} else if (item.task_id"), /T3S\.roNote/);
  assert.match(between("} else if (item.task_id && !FWX_W4_DEMO) {", "wrap.appendChild(acts);"), /t3Action/);
});

// ───────────── Gap #10: verified/connected only when the backend confirms ─────────────
function coreHarness(fetchImpl) {
  const src = between("  function validateCoreEndpoint(rawVal) {", "  function renderCoreConnect(");
  const toasts = [];
  const statusEl = { className: "", textContent: "" };
  const input = { value: "" };
  const state = { coreConfig: { mode: "bundled", endpoint: "", verified: false } };
  const ctx = {
    state, fetch: fetchImpl, AbortSignal, JSON, String, RegExp, Object, document: {}, showToast: (m) => toasts.push(m),
    savePass3State() {}, saveLivePrefs() {}, renderCoreConnect() {}, renderCoreConnect_preserve: null,
    $: (id) => (id === "coreCustomStatus" ? statusEl : (id === "customCoreEndpoint" ? input : null)),
    ENCRYPTION_META: {}
  };
  const verify = vm.runInNewContext(src + "\nverifyCustomCoreEndpoint", ctx, {
    filename: require.resolve("../web/index.html"),
    importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
  });
  return { verify, state, toasts, statusEl, input };
}

test("custom core: syntactically valid http endpoint is NOT verified until /v1/health confirms", async () => {
  const calls = [];
  const h = coreHarness(async (url) => { calls.push(url); return jsonRes(200, { ok: true, service: "fw-daemon" }); });
  h.input.value = "http://127.0.0.1:7842/";
  await h.verify("customCoreEndpoint");
  assert.deepEqual(calls, ["http://127.0.0.1:7842/v1/health"]);
  assert.equal(h.state.coreConfig.verified, true);
  assert.equal(h.state.coreConfig.note, "");
  assert.equal(h.toasts.at(-1), "Verified http://127.0.0.1:7842/. This page still uses its own daemon.");
});

test("custom core: ws endpoints probe the matching http(s) /v1/health", async () => {
  const calls = [];
  const h = coreHarness(async (url) => { calls.push(url); return jsonRes(200, { ok: true, service: "fw-daemon" }); });
  h.input.value = "wss://core.example.com:9000";
  await h.verify("customCoreEndpoint");
  assert.deepEqual(calls, ["https://core.example.com:9000/v1/health"]);
});

test("custom core: unreachable, HTTP error, wrong body and CORS block all stay unverified with a reason", async () => {
  for (const [impl, reason] of [
    [async () => { throw new TypeError("Failed to fetch"); }, /unreachable or blocked/],
    [async () => jsonRes(503, { error: "x" }), /HTTP 503/],
    [async () => jsonRes(200, { ok: true }), /unexpected health response/],
    [async () => jsonRes(200, { ok: true, service: "other" }), /unexpected health response/],
    [async () => jsonRes(200, { ok: false, service: "fw-daemon" }), /unexpected health response/],
    [async () => jsonRes(200, "not-an-object"), /unexpected health response/]
  ]) {
    const h = coreHarness(impl);
    h.input.value = "http://unreachable.test:7842";
    await h.verify("customCoreEndpoint");
    assert.equal(h.state.coreConfig.verified, false);
    assert.match(h.state.coreConfig.note, reason);
    assert.doesNotMatch(h.toasts.at(-1), /^Verified|^Connected|demo/i);
  }
});

test("custom core: binary paths and unix sockets are checked by the daemon, never the browser", async () => {
  const calls = [];
  const replies = {
    "/usr/local/bin/fw-core": { ok: true, kind: "binary", executed: false,
      checks: [{ check: "exists", ok: true }, { check: "regular_file", ok: true }, { check: "executable", ok: true }] },
    "unix:///run/fw.sock": { ok: false, kind: "unix_socket", checks: [{ check: "exists", ok: true }, { check: "accepts_connection", ok: false }] }
  };
  for (const value of Object.keys(replies)) {
    const h = coreHarness(async (url, opts) => { calls.push([url, opts.method, JSON.parse(opts.body)]); return jsonRes(200, replies[value]); });
    h.input.value = value;
    await h.verify("customCoreEndpoint");
    assert.equal(h.state.coreConfig.verified, value.startsWith("/"));
  }
  assert.deepEqual(calls.map((c) => c[0] + " " + c[1]), ["/v1/cores/verify POST", "/v1/cores/verify POST"]);
  assert.deepEqual(calls[0][2], { endpoint: "/usr/local/bin/fw-core" });
  const sock = coreHarness(async () => jsonRes(200, replies["unix:///run/fw.sock"]));
  sock.input.value = "unix:///run/fw.sock";
  await sock.verify("customCoreEndpoint");
  assert.equal(sock.state.coreConfig.note, "Unverified: daemon check failed: accepts connection");
  const bin = coreHarness(async () => jsonRes(200, replies["/usr/local/bin/fw-core"]));
  bin.input.value = "/usr/local/bin/fw-core";
  await bin.verify("customCoreEndpoint");
  assert.match(bin.state.coreConfig.note, /not launched/);
  assert.equal(bin.toasts.at(-1), "Verified /usr/local/bin/fw-core. This page still uses its own daemon.");
  for (const fail of [async () => { throw new Error("offline"); }, async () => jsonRes(400, { error: { code: "invalid_endpoint" } }),
    async () => jsonRes(200, { ok: true, checks: [] })]) {
    const h = coreHarness(fail);
    h.input.value = "/usr/local/bin/fw-core";
    await h.verify("customCoreEndpoint");
    assert.equal(h.state.coreConfig.verified, false);
    assert.match(h.state.coreConfig.note, /^Unverified: /);
  }
});

test("custom core: the probe path is one the page's own CSP allows", () => {
  const csp = rust("web_host_routes/web_ui.rs");
  assert.match(csp, /http:\/\/127\.0\.0\.1:\*\/v1\/health;/);
  assert.match(html, /\+ V1_ROUTES\.getHealth, \{ cache: "no-store"/);
});

test("custom core: a verified core reads as reachable, never as the core in use", () => {
  const src = between("  function renderCoreConnect(", "  function setEncryptionMode(");
  const els = {};
  const el = () => ({ classList: { toggle() {} }, setAttribute() {}, style: {}, className: "", textContent: "" });
  for (const id of ["coreModeStatusTag", "uthCoreBadge", "coreCustomStatus"]) els[id] = el();
  const state = { coreConfig: { mode: "custom", endpoint: "http://127.0.0.1:7842", verified: true } };
  const render = vm.runInNewContext(src + "\nrenderCoreConnect", { state, document: {}, $: (id) => els[id] || null });
  render();
  assert.equal(els.coreModeStatusTag.textContent, "Custom · Verified, not active");
  assert.doesNotMatch(els.coreModeStatusTag.className, /\bok\b/);
  assert.match(els.coreCustomStatus.textContent, /^Verified, not active · .*This page still uses its own daemon\.$/);
  assert.doesNotMatch(html, /Custom · Connected|Verify (&amp;|&) Connect/);
  state.coreConfig.mode = "bundled";
  render();
  assert.match(els.coreModeStatusTag.className, /\bok\b/);
});

test("custom core: invalid endpoints fail closed and a saved 'verified' flag is never restored", () => {
  assert.match(html, /state\.coreConfig\.verified = false; \/\* a handshake is per session/);
  assert.doesNotMatch(html, /Verified & connected \(demo\)|Connected \(Demo\)|Handshake verified/);
});

function licenseHarness(fetchImpl) {
  const src = between("  function setLicenseTag(text, ok) {", "  /* ──────────────────────────────────────────────────────────\n     COMPOSER");
  const toasts = [];
  const ribbon = { classList: { add(c) { this.hidden = c === "is-hidden"; }, hidden: false } };
  const els = {
    honorRibbon: ribbon,
    settingsLicenseTag: { textContent: "Personal Live", className: "tag ok" },
    settingsLicenseBtn: { textContent: "Unlock" }
  };
  const state = { licensed: false };
  const ctx = { state, fetch: fetchImpl, JSON, String, $: (id) => els[id] || null, showToast: (m) => toasts.push(m) };
  const api = vm.runInNewContext(src + "\n({unlockLicense, refreshLicenseTag})", ctx);
  return { ...api, state, toasts, els };
}

test("About only labels missing licenses unlocked under local fallback", async () => {
  for (const [status, perpetual_fallback, expected] of [["missing", true, "Local · Unlocked"],
    ["missing", false, "License missing"], ["expired", true, "License expired"]]) {
    const ui = licenseHarness(async () => jsonRes(200, {status, perpetual_fallback, valid:false}));
    await ui.refreshLicenseTag();
    assert.equal(ui.els.settingsLicenseTag.textContent, expected);
    assert.equal(ui.state.licensed, false);
  }
});

test("license: a plausible-looking key is not 'verified' unless the daemon says it is valid", async () => {
  const bodies = [];
  const rejected = licenseHarness(async (url, opts) => { bodies.push([url, opts.method, opts.body]); return jsonRes(400, { error: { code: "invalid_license" } }); });
  await rejected.unlockLicense("  FW4-HONOR-9274-UNLOCK ");
  assert.deepEqual(bodies, [["/v1/license/import", "POST", "FW4-HONOR-9274-UNLOCK"]]);
  assert.equal(rejected.state.licensed, false);
  assert.equal(rejected.els.honorRibbon.classList.hidden, false);
  assert.match(rejected.toasts.at(-1), /License not verified: invalid_license/);
  assert.doesNotMatch(rejected.toasts.at(-1), /FW4-HONOR/, "never echo key material");
  assert.equal(rejected.els.settingsLicenseBtn.textContent, "Unlock");

  const expired = licenseHarness(async () => jsonRes(200, { status: "expired", valid: false }));
  await expired.unlockLicense("signed-license-json");
  assert.equal(expired.state.licensed, false);
  assert.match(expired.toasts.at(-1), /not verified: license expired/);

  const down = licenseHarness(async () => { throw new Error("net"); });
  await down.unlockLicense("signed-license-json");
  assert.equal(down.state.licensed, false);
  assert.match(down.toasts.at(-1), /daemon unreachable/);

  const empty = licenseHarness(async () => { throw new Error("must not be called"); });
  await empty.unlockLicense("   ");
  assert.equal(empty.state.licensed, false);
});

test("license: daemon-confirmed valid license is the only path to Licensed/Verified", async () => {
  const ok = licenseHarness(async () => jsonRes(200, { status: "valid", valid: true, edition: "pro" }));
  await ok.unlockLicense("signed-license-json");
  assert.equal(ok.state.licensed, true);
  assert.equal(ok.els.honorRibbon.classList.hidden, true);
  assert.equal(ok.els.settingsLicenseTag.textContent, "Licensed");
  assert.equal(ok.els.settingsLicenseBtn.textContent, "Verified");
  assert.match(ok.toasts.at(-1), /verified by the daemon \(pro\)/);
});

test("license tag reflects daemon status or an explicit unknown, never a static claim", async () => {
  const valid = licenseHarness(async (url) => { assert.equal(url, "/v1/license"); return jsonRes(200, { status: "valid", valid: true }); });
  await valid.refreshLicenseTag();
  assert.deepEqual([valid.els.settingsLicenseTag.textContent, valid.els.settingsLicenseTag.className], ["Licensed", "tag ok"]);
  const missing = licenseHarness(async () => jsonRes(200, { status: "missing", valid: false }));
  await missing.refreshLicenseTag();
  assert.deepEqual([missing.els.settingsLicenseTag.textContent, missing.els.settingsLicenseTag.className], ["License missing", "tag amber"]);
  for (const impl of [async () => { throw new Error("x"); }, async () => jsonRes(503, { error: { code: "license_unavailable" } }), async () => jsonRes(200, {})]) {
    const h = licenseHarness(impl);
    await h.refreshLicenseTag();
    assert.deepEqual([h.els.settingsLicenseTag.textContent, h.els.settingsLicenseTag.className], ["License status unknown", "tag amber"]);
  }
  assert.match(httpRs, /"\/v1\/license" => Some\(Resource::License\)/);
  assert.match(httpRs, /LICENSE_IMPORT_PATH/);
  assert.match(fs.readFileSync("rust/crates/fw-http-proto/src/lib.rs", "utf8"),
    /LICENSE_IMPORT_PATH: &str = "\/v1\/license\/import"/);
  assert.doesNotMatch(html, /FW4-HONOR-9274-UNLOCK|clean\.length < 4/);
  await flush();
});

test("custom core: a stale /v1/health success cannot mark a newer endpoint verified", async () => {
  let releaseA;
  const fetchImpl = async (url) => {
    if (url.startsWith("http://a.test")) { await new Promise((r) => { releaseA = r; }); return jsonRes(200, { ok: true, service: "fw-daemon" }); }
    return jsonRes(503, { error: "x" });
  };
  const h = coreHarness(fetchImpl);
  h.input.value = "http://a.test:7842";
  const first = h.verify("customCoreEndpoint");
  await flush();
  h.input.value = "http://b.test:7842";
  await h.verify("customCoreEndpoint");
  assert.equal(h.state.coreConfig.verified, false);
  releaseA();
  await first;
  assert.equal(h.state.coreConfig.endpoint, "http://b.test:7842");
  assert.equal(h.state.coreConfig.verified, false, "stale endpoint A must not verify endpoint B");
  assert.match(h.state.coreConfig.note, /HTTP 503/);
  assert.match(h.toasts.at(-1), /HTTP 503/);
});

test("license import controls exist in the real HTML and are wired to the daemon import", async () => {
  const idCount = (id) => (html.match(new RegExp('\\bid="' + id + '"', "g")) || []).length;
  for (const id of ["settingsLicenseInput", "settingsLicenseBtn", "settingsLicenseTag", "honorKeyInput", "honorUnlockBtn"]) assert.equal(idCount(id), 1, "missing real element #" + id);
  assert.match(html, /<input[^>]*id="settingsLicenseInput"[^>]*>/);
  assert.match(html, /<button[^>]*id="settingsLicenseBtn"[^>]*>/);
  const wiring = between('if ($("settingsLicenseBtn")) $("settingsLicenseBtn").addEventListener("click", () => {', "});\n", html.indexOf('if ($("settingsLicenseBtn"))'));
  // Run the real wiring against elements that exist only because the HTML declares them.
  const calls = [];
  const els = { settingsLicenseInput: { value: "signed-license" }, settingsLicenseBtn: { addEventListener: (_e, fn) => { els.click = fn; } } };
  vm.runInNewContext(wiring + "});", { $: (id) => els[id] || null, unlockLicense: (v) => calls.push(v) });
  els.click();
  assert.deepEqual(calls, ["signed-license"]);
});
