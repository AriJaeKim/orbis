"use strict";

const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");
const read = (...parts) => fs.readFileSync(path.join(ROOT, ...parts), "utf8");
const projectsPart1 = read("web", "assets", "bundles", "projects-overhaul", "01-storage-key.js");
const projectsPart2 = read("web", "assets", "bundles", "projects-overhaul", "02-project-live-threads.js");
const prefsPart = read("web", "assets", "bundles", "dashboard", "04-normalize-pref-orbit.js");
const initPart = read("web", "assets", "bundles", "dashboard", "60-init.js");

function makeStorage(seed = {}) {
  const data = new Map(Object.entries(seed));
  const writes = [];
  return {
    data,
    writes,
    getItem(k) { return data.has(k) ? data.get(k) : null; },
    setItem(k, v) { writes.push([k, String(v)]); data.set(k, String(v)); },
    removeItem(k) { data.delete(k); },
  };
}

function makeProjectsEnv({ demo = false, seedProjects, generation = 0, fetchImpl = async () => { throw new Error("unexpected fetch"); } }) {
  const localStorage = makeStorage(seedProjects != null ? { "fw.projects.v1": seedProjects } : {});
  const events = [];
  const doc = {
    body: { appendChild() {} },
    documentElement: { dataset: demo ? { fwDemoMode: "true" } : {}, getAttribute: () => "default" },
    createElement: () => ({ id: "", style: {}, textContent: "", setAttribute() {}, appendChild() {}, replaceChildren() {}, append() {} }),
    getElementById: () => null,
    querySelector: () => null,
    querySelectorAll: () => [],
  };
  const win = {
    location: { protocol: "https:" },
    FW_DEMO: false,
    __fwPullToRefreshInstalled: true,
    fwDemoActive: () => doc.documentElement.dataset.fwDemoMode === "true" || win.FW_DEMO === true,
    fwOssOnboarding: { get generation() { return generation; } },
    addEventListener() {},
    dispatchEvent(ev) { events.push(ev.type); },
    localStorage,
  };
  const ctx = {
    window: win,
    globalThis: win,
    document: doc,
    localStorage,
    fetch: fetchImpl,
    Event: class Event { constructor(type) { this.type = type; } },
    crypto: { randomUUID: () => "uuid-1" },
    fwAfterPaint: (fn) => fn(),
    setTimeout: () => 0,
    clearTimeout() {},
    renderAll() {},
    renderOverviewPinned() {},
    renderHub() {},
    renderDetail() {},
    renderPrompter() {},
    liveQueueData: null,
  };
  // Slice the top of part 1 + part 2 up to window.FW_PROJECTS_API closing brace
  const p2End = projectsPart2.indexOf("  function esc(str)");
  assert.ok(p2End > 0, "esc marker missing");
  const script = projectsPart1 + "\n" + projectsPart2.slice(0, p2End) + "\n})();";
  vm.runInNewContext(script, ctx);
  return {
    win, doc, localStorage, events,
    setDemo(next) {
      if (next) doc.documentElement.dataset.fwDemoMode = "true";
      else delete doc.documentElement.dataset.fwDemoMode;
      generation += 1;
    },
  };
}

function makePrefsEnv({ demo = false, storageSeed = {}, cookie = "" }) {
  const localStorage = makeStorage(storageSeed);
  const cookieWrites = [];
  let cookieVal = cookie;
  const doc = {
    documentElement: { dataset: demo ? { fwDemoMode: "true" } : {} },
    get cookie() { return cookieVal; },
    set cookie(v) { cookieWrites.push(String(v)); cookieVal = String(v); },
  };
  const win = {
    location: { protocol: "https:" },
    localStorage,
    fwDemoActive: () => doc.documentElement.dataset.fwDemoMode === "true" || win.FW_DEMO === true,
  };
  const ctx = {
    window: win,
    document: doc,
    fwDemoActive: win.fwDemoActive,
    LIVE_PREFS_STORAGE_KEY: "fw_live_prefs_v1",
    LIVE_PREFS_COOKIE_NAME: "fw_live_prefs_v1",
    LIVE_PREFS_COOKIE_MAX_AGE: 31536000,
    BUILTIN_COMPOSER_PROVIDERS: ["Claude"],
    prefsHydrating: false,
    state: { mode: "default", theme: "dark", themeId: "obsidian", customTheme: null, backgroundStyle: "none",
      bgBlurPx: 6, bgDimPct: 45, companionEnabled: false, companionAvatar: "orb", companionName: "Mika",
      companionPersona: "Calm", tab: "overview", fleetSub: "overview", composer: { computer: "local", provider: "Auto", model: "Auto", effort: "Auto" },
      enabledProviders: { Claude: true }, customProviders: [], showOrbitThreads: false, muteOfflineOrbit: false,
      showOrbitLegend: false, orbitRingOrder: ["devices", "control", "providers"], orbitDensity: "calm",
      orbitDensityManual: false, maximizeUsage: { enabled: false, modules: {} }, overviewBlocks: {}, orbitView: "3d" },
    $: () => null,
    normalizeBgStyle: (v) => v || "none",
    normalizeCompanionAvatar: (v) => v || "orb",
    normalizeComposerComputer: (v) => v || "local",
    normalizeComposerProvider: (v) => v || "Auto",
    normalizeComposerEffort: (v) => v || "Auto",
    getModelsForProvider: () => ["Auto"],
    sanitizePlainProviderText: (v) => String(v || ""),
    sanitizeCustomModelsInput: (v) => String(v || ""),
  };
  const prefsEnd = prefsPart.indexOf("  const MODE_LABELS =");
  assert.ok(prefsEnd > 0, "MODE_LABELS marker missing");
  vm.runInNewContext(prefsPart.slice(0, prefsEnd), ctx);
  return { ctx, localStorage, cookieWrites, doc, getCookie: () => cookieVal };
}

const LEGACY_AND_PENDING = JSON.stringify([
  { id: "proj-sample-web", name: "Sample Web App" },
  { id: "proj-live-1", name: "Live Work", revision: 1, pendingSync: true, goal: "Keep me" },
]);

test("BL-1408 demo startup makes zero project, preference, cookie writes and emits no project update event", () => {
  const proj = makeProjectsEnv({ demo: true, seedProjects: LEGACY_AND_PENDING });
  assert.equal(proj.localStorage.writes.length, 0, "demo boot must not write fw.projects.v1");
  assert.equal(proj.events.length, 0, "demo boot must not dispatch fw:projects-updated");
  assert.equal(proj.localStorage.getItem("fw.projects.v1"), LEGACY_AND_PENDING, "seeded projects byte-identical");
  assert.equal(proj.win.FW_PROJECTS_API.list().length, 0, "demo mode does not expose live cached projects");

  const cookiePrefs = "fw_live_prefs_v1=" + encodeURIComponent(JSON.stringify({ mode: "engineer", themeId: "obsidian" }));
  const prefs = makePrefsEnv({ demo: true, storageSeed: {}, cookie: cookiePrefs });
  const read = prefs.ctx.readLivePrefs();
  assert.equal(read.mode, "engineer", "demo still reads saved prefs in memory");
  assert.equal(prefs.localStorage.writes.length, 0, "demo readLivePrefs must not backfill localStorage from cookie");
  prefs.ctx.saveLivePrefs();
  prefs.ctx.writeLivePrefsCookie('{"mode":"default"}');
  assert.equal(prefs.localStorage.writes.length, 0, "demo saveLivePrefs must not write localStorage");
  assert.equal(prefs.cookieWrites.length, 0, "demo must not write prefs cookie");
  assert.equal(prefs.getCookie(), cookiePrefs, "prefs cookie byte-identical");
  assert.match(initPart, /if \(savedPrefs && !fwDemoActive\(\)\) \{\s*saveLivePrefs\(\);/);
});

test("BL-1408 late pre-preview project GET resolving during demo mode never commits or emits", async () => {
  let resolveGet;
  const proj = makeProjectsEnv({
    demo: false,
    seedProjects: LEGACY_AND_PENDING,
    fetchImpl: () => new Promise((resolve) => { resolveGet = resolve; }),
  });
  // Live boot cleaned legacy sample once and retained pending edit
  assert.equal(proj.localStorage.writes.length, 1, "live boot runs legacy cleanup once");
  const afterCleanup = proj.localStorage.getItem("fw.projects.v1");
  const parsed = JSON.parse(afterCleanup);
  assert.equal(parsed.length, 1);
  assert.equal(parsed[0].id, "proj-live-1");
  assert.equal(parsed[0].pendingSync, true, "live boot retains pending edit");

  const pendingSync = proj.win.FW_PROJECTS_API.sync();
  await new Promise((resolve) => setImmediate(resolve));
  assert.equal(typeof resolveGet, "function");
  proj.setDemo(true);
  const writesBefore = proj.localStorage.writes.length;
  const eventsBefore = proj.events.length;
  resolveGet({
    ok: true,
    status: 200,
    json: async () => ({
      projects: [{ id: "proj-remote", name: "RemoteOverwrite", revision: 9 }],
      counts: { "proj-remote": { threads: 3 } },
      roots: ["repo"],
    }),
  });
  await pendingSync;
  assert.equal(proj.localStorage.writes.length, writesBefore, "late GET during demo must not write storage");
  assert.equal(proj.events.length, eventsBefore, "late GET during demo must not emit fw:projects-updated");
  assert.equal(proj.localStorage.getItem("fw.projects.v1"), afterCleanup, "storage byte-identical after late GET");
  assert.equal(proj.win.FW_PROJECTS_API.list()[0].id, "proj-live-1", "in-memory projects untouched");
});
