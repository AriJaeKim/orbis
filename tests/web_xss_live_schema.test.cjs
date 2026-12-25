"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");
const read = (rel) => fs.readFileSync(path.join(ROOT, rel), "utf8").replace(/\r\n/g, "\n");
const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");

function between(src, start, end, from = 0) {
  const a = src.indexOf(start, from);
  assert.notEqual(a, -1, "missing start marker: " + start);
  const b = src.indexOf(end, a + start.length);
  assert.notEqual(b, -1, "missing end marker: " + end);
  return src.slice(a, b);
}

function makeEl(tag = "div") {
  const listeners = new Map();
  return {
    tagName: tag.toUpperCase(),
    className: "",
    textContent: "",
    innerHTML: "",
    value: "",
    checked: false,
    hidden: false,
    children: [],
    dataset: {},
    style: {},
    attrs: {},
    classList: {
      set: new Set(),
      add(c) { this.set.add(c); },
      remove(c) { this.set.delete(c); },
      contains(c) { return this.set.has(c); },
      toggle(c, on) { const next = on === undefined ? !this.set.has(c) : !!on; if (next) this.set.add(c); else this.set.delete(c); return next; }
    },
    setAttribute(k, v) { this.attrs[k] = String(v); },
    getAttribute(k) { return this.attrs[k] ?? null; },
    append(...nodes) { this.children.push(...nodes); },
    appendChild(node) { this.children.push(node); return node; },
    replaceChildren(...nodes) { this.children = [...nodes]; },
    insertBefore(node) { this.children.unshift(node); return node; },
    querySelector() { return null; },
    querySelectorAll() { return []; },
    addEventListener(type, fn) {
      if (!listeners.has(type)) listeners.set(type, []);
      listeners.get(type).push(fn);
    },
    dispatchEvent(ev) {
      for (const fn of (listeners.get(ev.type) || [])) fn(ev);
    },
    focus() {}
  };
}

test("Safety Audit Log renders audit entries via textContent without DOM XSS and marks missing audit_log unknown", () => {
  const src = read("web/assets/bundles/dashboard/18-render-pipeline.js");
  const fnSrc = between(src, "  function renderSafety() {", "\n  function buildMachineSwipeCard(");
  const auditList = makeEl("div");
  const auditCountTag = makeEl("span");
  const nodes = { safetyAuditList: auditList, auditCountTag };
  const payload = '<img src=x onerror="alert(1)">';
  const ctx = vm.createContext({
    $: (id) => nodes[id] || null,
    renderGuardSettings() {},
    document: { createElement: (t) => makeEl(t) },
    liveData: { audit_log: [{ rule: payload, ts: "<b>12:00</b>", detail: "<script>evil()</script>", action: "BLOCK<svg>" }] },
    state: { audit: [{ rule: payload, ts: "<b>12:00</b>", detail: "<script>evil()</script>", action: "BLOCK<svg>" }] }
  });
  vm.runInContext(fnSrc, ctx);
  ctx.renderSafety();

  assert.equal(auditList.children.length, 1);
  const row = auditList.children[0];
  assert.equal(row.innerHTML, "", "row must not assign innerHTML");
  const main = row.children[0];
  const ruleSpan = main.children[0].children[0];
  const sub = main.children[1];
  const tag = row.children[1];
  assert.equal(ruleSpan.textContent, payload);
  assert.equal(sub.textContent, "<b>12:00</b> · <script>evil()</script>");
  assert.equal(tag.textContent, "BLOCK<svg>");
  assert.equal(auditCountTag.textContent, "1 live events");

  // Missing audit_log with empty state must report unknown, never 0 live events
  ctx.liveData = {};
  ctx.state.audit = [];
  ctx.renderSafety();
  assert.equal(auditCountTag.textContent, "Audit log unknown");
});

test("Orbit 2D SVG escapes data-node-id attribute to prevent attribute breakout", () => {
  const src = read("web/assets/bundles/dashboard/26-is-node-moving-in2-d.js");
  assert.match(src, /data-node-id="' \+ escapeHtml\(n\.id\) \+ '"/);
  assert.doesNotMatch(src, /data-node-id="' \+ n\.id \+ '"/);

  const escSrc = between(read("web/assets/bundles/dashboard/05-default-providers-catalog.js"), "  function escapeHtml(", "\n  const state =");
  const ctx = vm.createContext({});
  vm.runInContext(escSrc, ctx);
  const evilId = 'thread-gate-run-1" onclick="alert(1)\'';
  const escaped = ctx.escapeHtml(evilId);
  assert.ok(!escaped.includes('"') && !escaped.includes("'"));
  assert.ok(escaped.includes("&quot;") && escaped.includes("&#39;"));
});

test("/v1/live schema: fwNormalizeCollab and swimlanes fall back to gate_queue and collab without timeline_estimates", () => {
  const normSrc = between(read("web/assets/bundles/dashboard/10-render-maximize-usage.js"), "  function fwNormalizeWorktrees(", "  function saveInbox(");
  const escSrc = between(read("web/assets/bundles/dashboard/05-default-providers-catalog.js"), "  function escapeHtml(", "\n  const state =");
  const etaHelpers = between(read("web/assets/bundles/dashboard/51-sync-swimlane-group-toggle-ui.js"), "  function fmtEtaMins(", "\n  function fmtDateTimeShort(");
  const swimSrc = between(read("web/assets/bundles/dashboard/55-render-live-swimlanes.js"), "  function renderLiveSwimlanes(", "\n  function updateLivePrioritizationItems(");

  const els = {
    liveSwimlaneLanes: makeEl("div"),
    liveSwimlaneAxis: makeEl("div"),
    liveSwimlaneGuides: makeEl("div"),
    swimlaneEtaSummaryChip: makeEl("div"),
    liveSwimlaneEtaStrip: makeEl("div"),
    liveSwimlaneEtaBody: makeEl("div"),
    liveSwimlaneEtaLed: makeEl("span"),
    liveSwimlaneEtaPill: makeEl("span"),
    liveSwimlaneEtaSummary: makeEl("span")
  };
  const ctx = vm.createContext({
    window: {},
    $: (id) => els[id] || null,
    syncSwimlaneGroupToggleUi() {},
    normalizeSwimlaneGroupMode: () => "project",
    swimlaneGroupMode: "project",
    classifySwimlaneProject: () => "Daemon & Core",
    inferSwimlaneChip: () => ({ cls: "is-core", label: "CORE" }),
    shortSwimlanePrTitle: (t) => String(t || ""),
    fmtClockShort: (v) => String(v || "12:00"),
    fmtDurShort: (s) => (s != null ? s + "s" : "—"),
    fmtPctOrUnknown: (v) => (v == null ? "UNKNOWN" : v + "%"),
    fmtDateTimeShort: (v) => String(v || "—")
  });
  vm.runInContext(escSrc + "\n" + normSrc + "\n" + etaHelpers + "\n" + swimSrc, ctx);

  // 1. Native fw-daemon /v1/live shape: gate_queue + collab, NO timeline_estimates, NO recent_activity
  ctx.renderLiveSwimlanes({
    generated_at: "2026-12-25T01:00:00Z",
    gate_queue: {
      available: true,
      running: [{ id: "r1", pr: 661, head_short: "abc1234", runner_host: "Ariels-PC", elapsed_s: 120 }],
      queued: [{ id: "q1", pr: 662, head_short: "def5678", slot: "core" }]
    },
    collab: {
      available: true,
      count: 1,
      items: [{ timestamp: "2026-12-25 10:00", agent: "N", type: "STATUS", summary: "Deployed api-service worker update" }]
    },
    worktrees: { ok: true, total_count: 0, items: [] },
    open_prs: { ok: true, items: [] }
  });

  assert.equal(els.liveSwimlaneEtaPill.textContent, "1 RUN · 1 Q");
  assert.match(els.liveSwimlaneEtaSummary.textContent, /PR #661/);
  assert.match(els.liveSwimlaneEtaSummary.textContent, /1 queued/);
  assert.match(els.liveSwimlaneEtaBody.innerHTML, /PR #661/);
  assert.match(els.liveSwimlaneEtaBody.innerHTML, /Q#1 · PR #662/);
  assert.doesNotMatch(els.liveSwimlaneEtaBody.innerHTML, /0 running, 0 queued/);
  assert.match(els.swimlaneEtaSummaryChip.innerHTML, /1 running · 1 queued/);
  assert.match(els.liveSwimlaneLanes.innerHTML, /Deployed api-service worker update/);

  // 2. Unavailable gate_queue reports UNKNOWN honestly instead of 0 running / 0 queued
  ctx.renderLiveSwimlanes({
    generated_at: "2026-12-25T01:00:00Z",
    gate_queue: { available: false, running: [], queued: [] },
    collab: { available: false, count: 0, items: [] },
    worktrees: { ok: true, total_count: 0, items: [] },
    open_prs: { ok: true, items: [] }
  });
  assert.equal(els.liveSwimlaneEtaPill.textContent, "UNKNOWN");
  assert.match(els.liveSwimlaneEtaSummary.textContent, /unknown/i);
  assert.match(els.liveSwimlaneEtaBody.innerHTML, /unavailable/i);
});

test("applyLiveToOrbit normalizes data.collab and reports missing audit_log as UNKNOWN instead of 0 ev", () => {
  const normSrc = between(read("web/assets/bundles/dashboard/10-render-maximize-usage.js"), "  function fwNormalizeWorktrees(", "  function saveInbox(");
  const orbitSrc = between(read("web/assets/bundles/dashboard/24-apply-live-to-orbit.js"), "    function applyLiveToOrbit(", "\n    function getReachableEnabledSet(");
  const liveNodeState = {};
  const ctx = vm.createContext({
    window: {},
    lastLiveData: null,
    oState: { mode: "3d", isActive: false, webglActive: false },
    liveNodeState,
    nodes: [],
    liveOrbitKpis: null,
    dom: { svgFallback: { classList: { contains: () => false } } },
    guardModules: () => [],
    guardSummary: () => "Guard config unknown",
    t3AgentsReading: () => ({ label: "T3", desc: "", loadText: "0", latText: "—", status: "IDLE", tone: "ok", colorKey: "ok", isUnknown: false, isOff: false }),
    fmtPctOrUnknown: (v) => (v == null ? "UNKNOWN" : v + "%"),
    fmtDurShort: () => "1m",
    fmtClockShort: () => "10:00",
    fmtDateTimeShort: () => "Dec 25 10:00",
    computeSustainedFiringFromRuntime() {},
    noteLiveChange() {},
    renderLiveTelemetryFeed() {},
    syncThreadNodes() {},
    updateAllUI() {},
    updateOrbitLauncherSummary() {},
    syncSceneStyles() {},
    renderSvgFallback() {},
    requestRenderOnce() {}
  });
  vm.runInContext(normSrc + "\n" + orbitSrc, ctx);

  ctx.applyLiveToOrbit({
    collab: { available: true, count: 3, items: [{ timestamp: "t1", agent: "N", type: "STATUS", summary: "ok" }] },
    gate_queue: { available: true, running: [], queued: [] },
    worktrees: { ok: true, total_count: 0, items: [] }
  });

  assert.equal(liveNodeState["memory-sync"].loadText, "3 entries");
  assert.equal(liveNodeState["memory-sync"].status, "ACTIVE");
  assert.equal(liveNodeState["plugins"].loadText, "UNKNOWN");
  assert.equal(liveNodeState["plugins"].status, "UNKNOWN");
  assert.equal(liveNodeState["plugins"].isUnknown, true);

  // When audit_log is explicitly an array, display exact count
  ctx.applyLiveToOrbit({
    collab: { available: false, count: 0, items: [] },
    audit_log: [{ ts: "1", rule: "r", action: "ALLOW", detail: "ok" }, { ts: "2", rule: "r2", action: "HOLD", detail: "d" }],
    gate_queue: { available: true, running: [], queued: [] },
    worktrees: { ok: true, total_count: 0, items: [] }
  });
  assert.equal(liveNodeState["memory-sync"].loadText, "UNKNOWN");
  assert.equal(liveNodeState["memory-sync"].isUnknown, true);
  assert.equal(liveNodeState["plugins"].loadText, "2 ev");
  assert.equal(liveNodeState["plugins"].isUnknown, false);
});

test("Add Provider form persists Advanced fields via /v1/providers/custom, runs /v1/providers/eval after form.reset(), and rejects raw secrets", async () => {
  const dashSrc = read("web/assets/bundles/dashboard/47-handle-overview-block-toggle-click.js");
  const wireFormSrc = between(dashSrc, "    function wireAddProviderForm(", '\n    wireAddProviderForm("addProviderToggleBtn"');
  const pr4Src = read("web/assets/bundles/auto-mode-pr4-ui.js");
  const wireEvalSrc = between(pr4Src, "  function wireAddProviderEval(", "\n  // 2. Engineer / Complex Auto Mode Policy Panel");

  const form = makeEl("form");
  const fields = {
    settingsAddProviderForm: form,
    settingsAddProvName: Object.assign(makeEl("input"), { value: "DeepSeek Direct" }),
    settingsAddProvType: Object.assign(makeEl("select"), { value: "Cloud" }),
    settingsAddProvColor: Object.assign(makeEl("select"), { value: "accent" }),
    settingsAddProvHosts: Object.assign(makeEl("input"), { value: "https://api.deepseek.com/v1" }),
    settingsAddProvApiKey: Object.assign(makeEl("input"), { value: "ENV:DEEPSEEK_API_KEY" }),
    settingsAddProvModel: Object.assign(makeEl("input"), { value: "deepseek-reasoner" }),
    settingsAddProvSlots: Object.assign(makeEl("input"), { value: "4" }),
    settingsAddProvShort: Object.assign(makeEl("input"), { value: "Daily cap" }),
    settingsAddProvPct: Object.assign(makeEl("input"), { value: "10" }),
    settingsAddProvRemaining: Object.assign(makeEl("input"), { value: "/v1/models · Ready" })
  };
  form.reset = () => {
    for (const [k, el] of Object.entries(fields)) {
      if (k !== "settingsAddProviderForm") el.value = "";
    }
  };

  const calls = [];
  const toasts = [];
  const state = { providers: [], overviewBlocks: { providerBlocks: false } };
  const doc = {
    createElement: (tag) => {
      const node = makeEl(tag);
      return node;
    },
    getElementById: (id) => fields[id] || null
  };
  // Capture dynamically created checkbox inside wireAddProviderEval
  const origCreate = doc.createElement;
  doc.createElement = (tag) => {
    const node = origCreate(tag);
    const origSetAttr = node.setAttribute.bind(node);
    node.setAttribute = (k, v) => {
      origSetAttr(k, v);
      if (k === "id") fields[String(v)] = node;
    };
    return node;
  };

  const ctx = vm.createContext({
    window: { fwCustomProvidersPath: "/v1/providers/custom", fwDemoActive: () => false },
    document: doc,
    $: (id) => fields[id] || null,
    state,
    saveCustomization() {},
    applyOverviewBlockVisibility() {},
    renderOverviewStatus() {},
    renderQuotas() {},
    renderCustomizeModal() {},
    showToast: (m) => toasts.push(m),
    toast: (m) => toasts.push(m),
    isProOrEngineerMode: () => false,
    el: (tag, attrs, children) => {
      const node = doc.createElement(tag);
      if (attrs) {
        for (const [k, v] of Object.entries(attrs)) {
          if (k === "class") node.className = v;
          else if (v != null) node.setAttribute(k, String(v));
        }
      }
      for (const c of (children || [])) {
        if (typeof c !== "string" && c) node.appendChild(c);
      }
      return node;
    },
    fetch: async (url, init) => {
      calls.push({ url, method: init?.method || "GET", body: init?.body ? JSON.parse(init.body) : null });
      return { ok: true, status: 200, json: async () => ({ profile: { overall_score: 0.9 } }) };
    },
    apiJson: async (url, init) => {
      calls.push({ url, method: init?.method || "GET", body: init?.body ? JSON.parse(init.body) : null });
      return { profile: { overall_score: 0.9 } };
    }
  });
  vm.runInContext(wireFormSrc + "\n" + wireEvalSrc, ctx);
  ctx.wireAddProviderForm("settingsAddProviderToggleBtn", "settingsCancelAddProviderBtn", "settingsAddProviderForm", "settingsAddProv");
  ctx.wireAddProviderEval("settingsAddProviderForm", "settingsAddProv");

  form.dispatchEvent({ type: "submit", preventDefault() {} });
  await new Promise(setImmediate);

  assert.equal(state.providers.length, 1);
  assert.equal(state.providers[0].hosts, "https://api.deepseek.com/v1");
  assert.equal(state.providers[0].apiKeyEnv, "DEEPSEEK_API_KEY");
  assert.equal(state.providers[0].defaultModel, "deepseek-reasoner");
  assert.equal(state.providers[0].maxSlots, 4);

  const customCall = calls.find((c) => c.url === "/v1/providers/custom");
  const evalCall = calls.find((c) => c.url === "/v1/providers/eval");
  assert.ok(customCall, "expected POST /v1/providers/custom");
  assert.deepEqual(customCall.body, {
    id: "deepseek-direct",
    display_name: "DeepSeek Direct",
    kind: "deepseek",
    base_url: "https://api.deepseek.com/v1",
    api_key_env: "DEEPSEEK_API_KEY",
    default_model: "deepseek-reasoner"
  });
  assert.ok(evalCall, "expected POST /v1/providers/eval even after synchronous form.reset()");
  assert.deepEqual(evalCall.body, {
    provider: "deepseek-direct",
    model: "deepseek-reasoner",
    skip_eval: false
  });

  // Raw API key must be rejected and never persisted or posted
  calls.length = 0;
  fields.settingsAddProvName.value = "Bad Key Provider";
  fields.settingsAddProvApiKey.value = "sk-proj-neverpersist1234567890";
  form.dispatchEvent({ type: "submit", preventDefault() {} });
  await new Promise(setImmediate);
  assert.equal(calls.length, 0);
  assert.equal(state.providers.length, 1);
  assert.ok(toasts.some((t) => /raw API keys are never saved/i.test(t)));
});

test("Demo mode guard closes SSE stream on enterDemoMode and blocks SSE/theme sync when fwDemoActive() is true", async () => {
  const onboarding = require("../web/assets/oss_onboarding.js");
  let closed = false;
  const doc = {
    documentElement: { dataset: {} },
    body: makeEl("body"),
    createElement: (t) => makeEl(t),
    getElementById: (id) => (id === "ossDemoPreview" || id === "ossExitDemoBtn" || id === "ossDemoBanner" ? makeEl("div") : null),
    querySelector: () => null
  };
  const win = {
    fwLivePath: "/v1/live",
    location: { search: "", href: "http://localhost/", origin: "http://localhost" },
    __fwDelegateEventStream: { close() { closed = true; } }
  };
  const ctrl = onboarding.createController({ window: win, document: doc, fetch: null });
  await ctrl.enterDemoMode();
  assert.equal(closed, true, "enterDemoMode must close active EventSource stream");
  assert.equal(win.__fwDelegateEventStream, null);
  assert.equal(doc.documentElement.dataset.fwDemoMode, "true");

  // ui_theme_sync must not fetch when fwDemoActive() is true even if FW_DEMO is undefined
  const themeSync = require("../web/assets/ui_theme_sync.js");
  let themeFetches = 0;
  const themeCtrl = themeSync.createUiThemeController({
    window: { fwDemoActive: () => true },
    document: { documentElement: { setAttribute() {}, removeAttribute() {} }, addEventListener() {}, getElementById: () => null },
    fetchImpl: async () => { themeFetches++; return { ok: true, json: async () => ({}) }; }
  });
  themeCtrl.start();
  await themeCtrl.syncFromDaemon();
  await themeCtrl.patchDaemon({ theme_preset: "light" });
  assert.equal(themeFetches, 0);

  // Verify 10-t3-wake-markup and projects-overhaul gate live connections behind fwDemoActive()
  const wakeSrc = read("web/assets/bundles/console-polish/10-t3-wake-markup.js");
  assert.match(wakeSrc, /if \(!window\.fwDemoActive\?\.\(\)\)/);
  const projSrc = read("web/assets/bundles/projects-overhaul/01-storage-key.js");
  assert.match(projSrc, /const isDemoMode = \(\) => Boolean\(window\.fwDemoActive\?\.\(\) \|\| window\.FW_DEMO\);/);
  assert.match(projSrc, /const isConnected = \(\) => Boolean\(window\.location\?\.protocol\?\.startsWith\("http"\) && !isDemoMode\(\)\);/);
});

test("P3: single-quote escaping (&#39;) is present in console-polish, projects-overhaul, and web/index.html", () => {
  const cases = [
    ["web/assets/bundles/console-polish/01-recent-work.js", "  function esc(s) {", "\n  function setDrawerOpen("],
    ["web/assets/bundles/projects-overhaul/02-project-live-threads.js", "  function esc(str) {", "\n  function byId("],
    ["web/index.html", "  function escHtml(s) {", "\n  // The string renderer"]
  ];
  for (const [file, start, end] of cases) {
    const fnSrc = between(read(file), start, end);
    const fnName = start.includes("escHtml") ? "escHtml" : "esc";
    const ctx = vm.createContext({});
    vm.runInContext(fnSrc, ctx);
    const out = ctx[fnName](`a&b<c>d"e'f`);
    assert.equal(out, "a&amp;b&lt;c&gt;d&quot;e&#39;f", file + " must escape single quotes as &#39;");
  }
});
