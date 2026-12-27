const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const vm = require("node:vm");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const sections = require("../web/assets/settings_sections.js");
const bridge = require("../web/assets/settings_persistence_bridge.js");
const read = path => fs.readFileSync(require.resolve("../" + path), "utf8");
const dashboard = file => read("web/assets/bundles/dashboard/" + file + ".js");
const page = () => new JSDOM(read("web/index.html"), { url: "https://localhost/" }).window.document;

test("nine categories cover every catalog group once and navigate to real editors", () => {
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
    "Pro Routing Rules", "Connect a page to Orbis", "Connected browsers",
    "Import & Export", "Check this computer", "Peer Nodes",
  ].sort());
  assert.deepEqual(titles.slice().sort(), catalog.sort());
  const [category, editor] = doc.querySelectorAll("#settingsDirectory select");
  assert.equal(category.options.length, 10);
  const emit = (el, type) => el.dispatchEvent(new doc.defaultView.Event(type));
  category.value = "Appearance";
  emit(category, "change");
  const input = doc.getElementById("settingsSearchInput");
  input.value = "font";
  emit(input, "input");
  assert.equal(editor.options.length, 2);
  let opened = 0;
  doc.getElementById("settingsTabAppearance").addEventListener("click", () => opened++);
  editor.value = "Font Size";
  emit(editor, "change");
  assert.equal(opened, 1);
  assert.equal(input.value, "");
  assert.equal(doc.getElementById("settingsFontSizeGroup").classList.contains("is-collapsed"), false);
  doc.defaultView.close();
});

test("late-mounted settings use the original editor and preserve its listeners", () => {
  const doc = page();
  sections.mount(doc);
  const card = doc.createElement("section");
  card.className = "setting-group";
  card.innerHTML = '<div class="setting-group-label">Drawer Swipes</div><button>Save</button>';
  doc.getElementById("settingsPageGeneral").append(card);
  let saves = 0;
  card.querySelector("button").onclick = () => saves++;
  const select = doc.querySelector('[aria-label="Open setting"]');
  select.value = "Drawer Swipes";
  select.dispatchEvent(new doc.defaultView.Event("change"));
  assert.equal(doc.activeElement, card.firstChild);
  card.querySelector("button").click();
  assert.equal(saves, 1);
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
  sub.textContent = "Standard pacing (~40% baseline) · Codex active (2%)";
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
    renderMaxTokenProviderChips() {}, syncTimelineQuotaSummary() {}, maxUsageLive: () => true,
  });
  vm.runInContext(dashboard("10-render-maximize-usage"), context);
  context.renderMaximizeUsage();
  assert.equal($("maxuMasterLed").classList.contains("ok"), false);
  assert.equal($("maxuLiveStatusPill").classList.contains("is-on"), false);
  assert.match($("settingsMaxUsageNote").textContent, /daemon/);
  for (const key of keys) assert.equal($("maxuGain-" + key).textContent, "");
  proj.telemetryUnknown = false;
  context.renderMaximizeUsage();
  assert.doesNotMatch($("maximizeUsageCard").textContent, /\+\d+%|~40%|96%/);
  doc.defaultView.close();
});
