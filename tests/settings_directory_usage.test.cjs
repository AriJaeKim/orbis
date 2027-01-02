const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const sections = require("../web/assets/settings_sections.js");
const bridge = require("../web/assets/settings_persistence_bridge.js");
const read = path => fs.readFileSync(require.resolve("../" + path), "utf8");
const dashboard = file => read("web/assets/bundles/dashboard/" + file + ".js");
const page = () => new JSDOM(require("./support/web_page.cjs").rawPage(), { url: "https://localhost/" }).window.document;

test("four groups cover every catalog group once and navigate to real editors", () => {
  const doc = page();
  sections.mount(doc);
  const titles = Object.values(sections.CATEGORIES).flat();
  const catalog = read("docs/FEATURE_CATALOG.md").split("\n")
    .filter(line => /^\| Settings groups \| (Live & Wired|Partially Wired \/ Drifted) \|/.test(line))
    .flatMap(line => Array.from(line.matchAll(/`([^`]+)`/g), m => m[1]));
  assert.equal(titles.length, 76);
  const late = titles.filter(title => !sections.findEditor(doc, title));
  assert.deepEqual(late.sort(), [
    "Pick a project folder & start", "Drawer Swipes", "Reset Layout (Per Page)",
    "Per-Provider Granularity", "Quick Connect", "Auto Mode Policy & Routing Matrix",
    "Engine Limits & Refill", "Model + Effort Routing", "Multi-Project Elastic Pools",
    "Pro Routing Rules", "Connect a page to Orbis", "Connected browsers and phones",
    "Import & Export", "Check this computer", "Peer Nodes",
  ].sort());
  assert.deepEqual(titles.slice().sort(), catalog.sort());
  assert.deepEqual(Object.keys(sections.CATEGORIES),
    ["General", "Appearance", "Providers & Routing", "System & Safety"]);
  assert.deepEqual(sections.INDEX.map(item => item.title), titles);
  assert.deepEqual([...doc.querySelectorAll("#settingsPageTabs button:not([hidden])")].map(b => b.textContent),
    Object.keys(sections.CATEGORIES));
  assert.equal(doc.querySelector("#settingsDirectory select"), null);
  const input = doc.getElementById("settingsSearchInput");
  input.value = "font";
  input.dispatchEvent(new doc.defaultView.Event("input"));
  const results = doc.querySelectorAll("#settingsDirectory button");
  assert.deepEqual([...results].map(b => b.textContent), ["Font Size"]);
  let opened = 0;
  doc.getElementById("settingsTabAppearance").addEventListener("click", () => opened++);
  results[0].click();
  assert.ok(doc.getElementById("settingsDirectory").hidden);
  assert.equal(opened, 1);
  assert.equal(input.value, "");
  assert.equal(doc.getElementById("settingsFontSizeGroup").classList.contains("is-collapsed"), false);
  doc.defaultView.close();
});

test("all 15 late groups focus their original editor, including Routing in Fleet Safety", () => {
  const doc = page();
  sections.mount(doc);
  const $ = id => doc.getElementById(id);
  const late = Object.values(sections.CATEGORIES).flat().filter(title => !sections.findEditor(doc, title));
  assert.equal(late.length, 15);
  const input = $("settingsSearchInput");
  let openedSafety = 0, clicks = 0;
  $("engineJumpSafetyBtn").onclick = () => { openedSafety++; $("fleet-safety").classList.add("is-active"); };
  for (const title of late) {
    let target;
    if (title === "Pro Routing Rules") {
      const source = read("web/assets/bundles/ux-w2/05-on-applied.js");
      $("settingsPageGeneral").append(vm.runInNewContext(
        source.slice(source.indexOf("const routing = document"), source.indexOf("const anchor =")) + "routing",
        { document: doc }));
      const cols = doc.createElement("div");
      cols.id = "fwW4SafetyCols";
      $("fleetSafetyProSection").append(cols);
      const move = read("web/assets/bundles/ux-w4/01-fwx-w4-demo.js");
      vm.runInNewContext(move.slice(move.indexOf("function moveGroups()"), move.indexOf("async function initPacing")) +
        "moveGroups()", { $ });
      target = $("fwxRoutingAdd");
    } else {
      const card = doc.createElement("section");
      card.className = "setting-group";
      target = doc.createElement("div");
      target.className = "setting-group-label";
      target.textContent = title;
      if (title === "Connect a page to Orbis") target.id = "fwPairingPrompt";
      card.append(target);
      const root = title === "Pick a project folder & start" ? doc.querySelector(".onboarding-body") : $("settingsPageGeneral");
      root.append(card);
    }
    target.onclick = () => clicks++;
    input.value = title;
    input.dispatchEvent(new doc.defaultView.Event("input"));
    const result = [...doc.querySelectorAll("#settingsDirectory button")].find(b => b.textContent === title);
    assert.ok(result, title);
    result.click();
    assert.equal(doc.activeElement, target, title);
    target.click();
  }
  assert.equal(openedSafety, 1);
  assert.ok($("fwxRoutingDetails").open);
  assert.equal(clicks, 15);
  doc.defaultView.close();
});

test("device and daemon stores label the verified scope", async () => {
  const data = new Map();
  const local = bridge.createLocalStore({ key: "test", storage: {
    setItem: (key, value) => data.set(key, value), getItem: key => data.get(key),
  } });
  assert.equal((await bridge.persistVerified(local, true)).scope, "device");
  const http = bridge.createHttpStore({ fetch: async () => ({ ok: true, json: async () => true }) });
  assert.equal((await bridge.persistVerified(http, true)).scope, "daemon");
});

test("fleet loading, unknown, stale and malformed readings never receive a positive tag", async () => {
  const doc = page();
  const context = vm.createContext({ document: doc });
  vm.runInContext(dashboard("19-render-fleet"), context);
  for (const id of ["dfhStatusLed", "dfhDevicesCountTag", "dfhSummaryTag", "timelineQuotaSummaryPill", "obPillarDevicesTag"]) {
    assert.equal(doc.getElementById(id).classList.contains("ok"), false, id);
  }
  const pill = doc.getElementById("timelineQuotaSummaryPill");
  const sub = doc.getElementById("timelineQuotaSummarySub");
  sub.textContent = "Standard pacing · Codex active (2%)";
  pill.className = "tag ok";
  pill.textContent = "Claude 37% · Codex Unknown";
  await Promise.resolve();
  assert.equal(pill.classList.contains("ok"), false);
  assert.equal(sub.textContent, "Standard pacing · Codex active (2%)");
  for (const age_s of [undefined, null, -1, "3", 180, NaN]) {
    assert.notEqual(context.storeStatus({ available: true, age_s }).tone, "ok");
  }
  assert.equal(context.storeStatus({ available: true, age_s: 0 }).tone, "ok");
  doc.defaultView.close();
});

test("Maximize Token removes unmeasured gains and holds unknown providers", () => {
  const doc = page();
  const $ = id => doc.getElementById(id);
  const keys = ["kickoff", "glidePath", "endBurn", "cacheBatch", "spillover"];
  const proj = { enabled: true, activeCount: 5, total: 5, telemetryUnknown: true, providers: [],
    unknownProviders: [], eligibleProviders: [], gain: 56, projected: 96 };
  const context = vm.createContext({
    document: doc, window: doc.defaultView, $, MAX_USAGE_LEVERS: keys.map(key => ({ key })),
    state: { maximizeUsage: { enabled: true, modules: Object.fromEntries(keys.map(key => [key, true])) } },
    computeMaxUsageProjection: () => proj, getMaximizeUsageLiveCopy: () => ({ badgeText: "Maximize Token: HOLD" }),
    renderMaxTokenProviderChips() {}, syncTimelineQuotaSummary() {}, maxUsageScope: () => "Confirmed by daemon", maxUsageEditable: () => true, hydrateLiveMaximizeUsage() {},
  });
  vm.runInContext(dashboard("10-render-maximize-usage"), context);
  context.renderMaximizeUsage();
  assert.equal($("maxuMasterLed").classList.contains("ok"), false);
  assert.equal($("maxuLiveStatusPill").classList.contains("is-on"), false);
  assert.match($("settingsMaxUsageNote").textContent, /daemon/);
  for (const key of keys) {
    assert.equal($("maxuGain-" + key), null);
    assert.equal($("maxuSwitch-" + key).getAttribute("aria-checked"), "true");
  }
  proj.telemetryUnknown = false;
  context.renderMaximizeUsage();
  assert.doesNotMatch($("maximizeUsageCard").textContent, /\+\d+%|~40%|96%/);
  doc.defaultView.close();
});

function usage(t) {
  const doc = page();
  t.after(() => doc.defaultView.close());
  const $ = id => doc.getElementById(id);
  const keys = ["kickoff", "glidePath", "endBurn", "cacheBatch", "spillover"];
  const modules = Object.fromEntries(keys.map(key => [key, true]));
  const record = { enabled: false, modules, cache_quote: { provider: "lab", model: "tiny" } };
  const writes = [], toasts = [];
  const server = { record };
  const context = vm.createContext({
    document: doc, window: doc.defaultView, $, liveData: null, liveRenderFp: {},
    state: { providers: [], maximizeUsage: { enabled: true, modules: {} } },
    MAX_USAGE_LEVERS: keys.map(key => ({ key })), escapeHtml: String, fmtPctOrUnknown: () => "Unknown",
    saveLivePrefs() {}, renderOverviewStatus() {}, showToast: text => toasts.push(text),
    async fetch(path, init) {
      assert.equal(path, "/v1/toggles");
      if (init.method === "PATCH") {
        const body = JSON.parse(init.body);
        writes.push(body);
        if (server.reject) return { ok: false, status: 409 };
        if (!server.ignore) server.record = body.maximize_usage;
      }
      return { ok: true, json: async () => ({ toggles: { maximize_usage: structuredClone(server.record) } }) };
    },
  });
  const defs = dashboard("08-render-pro-env-settings");
  vm.runInContext(defs.slice(defs.indexOf("const MAX_USAGE_STORAGE_KEY")) +
    dashboard("09-save-maximize-usage") + dashboard("10-render-maximize-usage"), context);
  const stored = () => JSON.parse(doc.defaultView.localStorage.getItem(vm.runInContext("MAX_USAGE_STORAGE_KEY", context)));
  return { context, $, record, server, writes, toasts, stored, flush: () => new Promise(resolve => setImmediate(resolve)) };
}

test("first read gates every switch and saves compare the full record including cache quotes", async t => {
  const { context, $, record, writes, flush } = usage(t);
  const hydrate = context.hydrateLiveMaximizeUsage();
  for (const id of ["maxuMasterToggle", "settingsMaxUsageToggle", "maxuSwitch-kickoff"]) assert.ok($(id).disabled);
  assert.equal(context.setMaxUsageEnabled(true), false);
  await hydrate;
  assert.equal(writes.length, 0);
  assert.equal($("settingsMaxUsageToggle").getAttribute("aria-checked"), "false");
  context.setMaxUsageEnabled(true);
  assert.match($("maxuReadoutSummary").textContent, /Saving to daemon/);
  assert.equal(context.setMaxUsageEnabled(false), false);
  await flush();
  assert.deepEqual(writes, [{ expected_maximize_usage: record, maximize_usage: { ...record, enabled: true } }]);
  assert.match($("settingsMaxUsageNote").textContent, /Confirmed by/);
  assert.ok(!$("settingsMaxUsageToggle").disabled);
  const copy = context.getMaximizeUsageLiveCopy({ enabled: true, activeCount: 5, total: 5, providers: [], projected: 96 });
  assert.doesNotMatch(JSON.stringify(copy), /40%|96%|projected/i);
});

test("concurrent edits, rejected writes and wrong acknowledgments need a fresh read", async t => {
  const { context, $, record, server, writes, toasts, stored, flush } = usage(t);
  await context.hydrateLiveMaximizeUsage();
  server.record = { ...record, cache_quote: { ...record.cache_quote, model: "changed" } };
  context.setMaxUsageEnabled(true);
  await flush();
  assert.equal(writes.length, 0);
  assert.match($("settingsMaxUsageNote").textContent, /Changed elsewhere/);
  assert.ok($("maxuMasterToggle").disabled);
  $("settingsMaxUsageNoteRetry").click();
  await flush();
  server.reject = true;
  context.setMaxUsageEnabled(true);
  await flush();
  assert.match($("settingsMaxUsageNote").textContent, /Changed elsewhere/);
  assert.equal(stored().enabled, false, "a refused change is not kept in this browser");
  await context.hydrateLiveMaximizeUsage();
  server.reject = false;
  server.ignore = true;
  context.setMaxUsageEnabled(true);
  await flush();
  assert.match($("settingsMaxUsageNote").textContent, /^Daemon settings unconfirmed/);
  assert.equal(stored().enabled, false);
  assert.deepEqual(toasts, Array(3).fill("Maximize Token Mode was not saved"));
  assert.equal($("maxuMasterToggle").getAttribute("aria-checked"), "false");
  context.window.FW_DEMO = true;
  context.setMaxUsageEnabled(true);
  assert.equal(writes.length, 2);
  assert.match($("settingsMaxUsageNote").textContent, /on this browser only$/);
});

test("legacy Settings deep links expose their full group and clearing a search preserves it", async t => {
  const doc = page(), w = doc.defaultView;
  t.after(() => w.close());
  sections.mount(doc);
  const $ = id => doc.getElementById(id);
  const source = dashboard("47-handle-overview-block-toggle-click");
  const switchPage = vm.runInNewContext(source.slice(source.indexOf("const SETTINGS_PAGES ="),
    source.indexOf("let settingsOpenId")) + "switchSettingsPage", { document: doc, state: {}, $ });
  vm.runInNewContext(read("web/assets/bundles/settings-search.js"), { document: doc, MutationObserver: w.MutationObserver });
  for (const [alias, expected] of [["orbit", ["appearance", "orbit"]], ["about", ["engine", "about"]],
    ["appearance", ["appearance", "orbit"]], ["general", ["general"]]]) {
    switchPage(alias);
    await Promise.resolve();
    assert.deepEqual([...doc.querySelectorAll(".settings-page.is-active")].map(p => p.dataset.settingsPagePanel), expected);
    const visible = doc.querySelectorAll("#settingsPageTabs [aria-selected=true]:not([hidden])");
    assert.equal(visible.length, 1);
    assert.equal(visible[0].dataset.settingsPage, expected[0]);
  }
  const input = $("settingsSearchInput");
  input.value = "Font Size";
  input.dispatchEvent(new w.Event("input"));
  assert.ok($("settingsPageGeneral").classList.contains("is-search-hidden"));
  assert.ok(!$("settingsPageAppearance").classList.contains("is-search-hidden"));
  input.value = "";
  input.dispatchEvent(new w.Event("input"));
  assert.ok($("settingsPageGeneral").classList.contains("is-active"));
  assert.equal(doc.querySelector(".is-search-hidden"), null);
});
