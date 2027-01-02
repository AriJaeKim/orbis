"use strict";

const { describe, it } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");
const readLf = (rel) => fs.readFileSync(path.join(ROOT, rel), "utf8").replace(/\r\n/g, "\n");

const HTML = require("./support/web_page.cjs").rawPage().replace(/\r\n/g, "\n");
const dashboard = require("./support/web_page.cjs").bundle("dashboard.js").replace(/\r\n/g, "\n");
const PART_16 = dashboard.slice(dashboard.indexOf("  function revealWorkTarget"), dashboard.indexOf("  function renderOverviewStatus("));
const PART_17 = dashboard.slice(dashboard.indexOf("  const HOME_ACTIVE_DELEGATE_STATES"), dashboard.indexOf("  function renderPipeline("));
const OVERVIEW_CSS = readLf("web/assets/bundles/overview-extras.css");

const HC_CSS_MARKER = "/* ── High-Signal Home Operational Cockpit";

function createFakeEl(tag, id = "") {
  const listeners = new Map();
  const attrs = new Map();
  const classes = new Set();
  const children = [];
  return {
    tagName: String(tag || "DIV").toUpperCase(),
    id,
    className: "",
    textContent: "",
    type: "",
    open: false,
    dataset: {},
    style: {},
    children,
    scrolled: false,
    clicked: false,
    classList: {
      add: (...names) => names.forEach((n) => classes.add(n)),
      remove: (...names) => names.forEach((n) => classes.delete(n)),
      contains: (n) => classes.has(n),
    },
    get firstChild() { return children[0] || null; },
    hasAttribute(k) { return attrs.has(k); },
    focus() { this.focused = true; },
    setAttribute(k, v) { attrs.set(k, String(v)); },
    getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
    append(...nodes) { children.push(...nodes); },
    appendChild(node) { children.push(node); return node; },
    removeChild(node) {
      const idx = children.indexOf(node);
      if (idx >= 0) children.splice(idx, 1);
      return node;
    },
    replaceChildren(...nodes) { children.length = 0; children.push(...nodes); },
    addEventListener(type, fn) { listeners.set(type, fn); },
    dispatch(type, ev = {}) { listeners.get(type)?.(ev); },
    scrollIntoView() { this.scrolled = true; },
    click() { this.clicked = true; listeners.get("click")?.({}); },
    querySelectorAll() { return []; },
  };
}

function collectText(node) {
  if (!node) return "";
  if (typeof node === "string") return node;
  return String(node.textContent || "") + node.children.map(collectText).join(" ");
}

function collectByAttr(node, attr) {
  const out = [];
  if (!node || typeof node !== "object") return out;
  if (node.getAttribute?.(attr) != null) out.push(node);
  for (const child of node.children || []) out.push(...collectByAttr(child, attr));
  return out;
}

function loadCockpit(options = {}) {
  const elements = new Map();
  const ensure = (id, tag = "div") => {
    if (!elements.has(id)) elements.set(id, createFakeEl(tag, id));
    return elements.get(id);
  };
  for (const id of [
    "homeCockpit", "homeCockpitUpdated", "homeCockpitRefreshBtn", "homeHealth",
    "backlogPanel", "fleet-schedules", "overviewParallelLanesPanel", "openSettingsBtn",
  ]) ensure(id);
  ensure("fwApprovalInbox", "details");
  ensure("peerNodes", "details");

  const calls = { switchTab: [], switchFleetSub: [], openSettings: [], openSetup: 0, fetch: [], createEl: [] };
  const docListeners = new Map();
  const winListeners = new Map();
  const state = { tab: options.tab ?? "home", mode: options.mode ?? "engineer" };
  const docElAttrs = new Map(options.dataMode ? [["data-mode", options.dataMode]] : []);
  const document = {
    hidden: Boolean(options.hidden),
    activeElement: null,
    documentElement: {
      getAttribute: (k) => (docElAttrs.has(k) ? docElAttrs.get(k) : null),
      setAttribute: (k, v) => docElAttrs.set(k, String(v)),
    },
    createElement: (tag) => {
      calls.createEl.push(String(tag).toLowerCase());
      const el = createFakeEl(tag);
      el.focus = function () { this.focused = true; document.activeElement = this; };
      return el;
    },
    createElementNS: (_ns, tag) => createFakeEl(tag),
    getElementById: (id) => elements.get(id) || null,
    addEventListener: (type, fn) => docListeners.set(type, fn),
  };
  const ctx = vm.createContext({
    document,
    state,
    liveData: options.liveData ?? null,
    liveFetchErr: options.liveFetchErr ?? null,
    liveUsingCachedSnapshot: Boolean(options.cached),
    fwDemoActive: () => Boolean(options.demo),
    $: (id) => elements.get(id) || null,
    switchTab: (tab) => { calls.switchTab.push(tab); state.tab = tab; },
    switchFleetSub: (sub) => { calls.switchFleetSub.push(sub); },
    openPrView: (snap) => {
      const items = Array.isArray(snap?.items) ? snap.items : [];
      const conflicts = items.filter((p) => p && p.mergeable === "CONFLICTING");
      return { visible: items, recent: items, conflicts, label: String(snap?.count ?? items.length) };
    },
    fmtDurShort: (s) => `${Math.floor(s / 60)}m`,
    fmtClockShort: () => "10:15",
    fwVisibleInterval: () => {},
    fetch: options.fetch ?? (async (url) => {
      calls.fetch.push(url);
      return { ok: false, json: async () => null };
    }),
    AbortSignal: globalThis.AbortSignal,
    Date,
    Object,
    Array,
    Number,
    String,
    Boolean,
    Math,
    Promise,
    Set,
    Map,
  });
  ctx.window = ctx;
  ctx.addEventListener = (type, fn) => winListeners.set(type, fn);
  if (options.withOpenSettings !== false) ctx.fwOpenSettings = (page) => calls.openSettings.push(page || "default");
  if (options.withOnboarding !== false) ctx.fwOnboardingCards = { openSetup: () => { calls.openSetup += 1; } };

  const slice16 = PART_16.slice(PART_16.indexOf("  function navigateHomeTarget"));
  const slice17 = PART_17;
  assert.ok(slice16.includes("HOME_QUICK_ACCESS"), "missing quick access registry in 16-render-companion-widget.js");
  assert.ok(slice17.includes("fwHomeCockpitModel"), "missing cockpit model in 17-render-overview-status.js");
  const reveal = PART_16.slice(PART_16.indexOf("  function revealWorkTarget"), PART_16.indexOf("  function wireDestinations"));
  vm.runInContext(reveal + slice16 + "\n" + slice17, ctx, { filename: "home_cockpit_slices.js" });

  return { api: ctx.window.fwHomeCockpit, ctx, elements, calls, document, state, docListeners, winListeners };
}

describe("Web High-Signal Home Operational Cockpit", () => {
  it("preserves legacy Home IDs and mounts the cockpit root in web/index.html", () => {
    const homeSection = HTML.match(/<section[^>]*id="tab-home"[^>]*>[\s\S]*?<\/section>/);
    assert.ok(homeSection, "missing #tab-home section");
    for (const id of [
      "homeHealth", "homeCockpit", "homeCockpitUpdated", "homeCockpitRefreshBtn",
      "homeDecisions", "homeJobs", "homeUsage", "homeProjects",
    ]) {
      assert.ok(homeSection[0].includes(`id="${id}"`), `missing #${id} inside #tab-home`);
    }
  });

  it("fails closed with Unknown/Unavailable when live or aux data is missing or disconnected (never fake 0s)", () => {
    const { api } = loadCockpit();
    const empty = api.buildModel(null, {}, false);
    for (const p of empty.providers) {
      assert.equal(p.ok, false);
      assert.equal(p.valText, "Unknown");
      assert.equal(p.pace, "Unknown");
      assert.equal(p.resetText, "Unavailable");
    }
    assert.equal(empty.fleet.ramText, "Unknown");
    assert.equal(empty.fleet.cpuText, "Unknown");
    assert.equal(empty.fleet.peersText, "Unavailable");
    assert.equal(empty.fleet.syncText, "Unknown");
    assert.equal(empty.workers.promptsText, "Unknown");
    assert.equal(empty.workers.delegatesText, "Unknown");
    assert.equal(empty.workers.approvalsText, "Unknown");
    assert.equal(empty.prsGate.prText, "Unavailable");
    assert.equal(empty.prsGate.gateText, "Unavailable");
    assert.equal(empty.compute.colabText, "Unavailable");
    assert.equal(empty.compute.llmText, "Unavailable");
    assert.equal(empty.compute.docText, "Unavailable");
  });

  it("distinguishes genuine zeros from missing readings and surfaces live pace/reset/peer/compute telemetry", () => {
    const { api } = loadCockpit();
    const model = api.buildModel(
      {
        generated_at: "2026-12-30T10:15:00Z",
        providers: {
          level: "WARN",
          claude: { ok: true, session_pct: 84.2, weekly_pct: 51, session_left_s: 3600 },
          codex: { ok: true, session_pct: 0, weekly_pct: 12, weekly_left_s: 7200 },
          gemini: { ok: false },
        },
        hardware: { ram: { used_pct: 61.5, used_gb: 39.4, total_gb: 64 }, cpu_pct: 28 },
        active_prompts: [],
        gate_queue: { available: true, running: [{ pr: 816 }], queued: [], counts: { passed: 42 } },
        open_prs: { ok: true, count: 2, items: [{ number: 816, isDraft: true }, { number: 817, mergeable: "CONFLICTING" }] },
      },
      {
        peers: { peers: [{ status: "online" }, { status: "offline" }], config_sync: { status: "in_sync" } },
        approvals: { requests: [{ state: "waiting_for_input" }, { state: "approved" }] },
        delegates: { delegates: [] },
        colab: { status: "running", gpu_tier: "l4" },
        localLlm: { status: "stopped" },
        doctor: { memory: { level: "ok" }, disk: { level: "warning" } },
      },
      true,
    );

    const [claude, codex, gemini] = model.providers;
    assert.equal(claude.pace, "SLOW");
    assert.equal(claude.valText, "5h 84.2% · 7d 51%");
    assert.equal(claude.resetText, "Resets in 60m");
    assert.equal(codex.pace, "ON PACE");
    assert.equal(codex.valText, "5h 0% · 7d 12%");
    assert.equal(gemini.valText, "Unknown");
    assert.equal(model.fleet.ramText, "61.5% (39.4/64G)");
    assert.equal(model.fleet.cpuText, "28%");
    assert.equal(model.fleet.peersText, "1/2 linked");
    assert.equal(model.fleet.syncText, "In sync");
    assert.equal(model.workers.promptsText, "0");
    assert.equal(model.workers.delegatesText, "0");
    assert.equal(model.workers.approvalsText, "1");
    assert.equal(model.prsGate.prText, "2 open");
    assert.equal(model.prsGate.prSub, "1 conflicts · 1 drafts");
    assert.equal(model.prsGate.gateText, "1 running · 0 queued");
    assert.equal(model.prsGate.gateSub, "42 passed");
    assert.equal(model.compute.colabText, "Running · L4");
    assert.equal(model.compute.llmText, "Stopped");
    assert.equal(model.compute.docText, "Pressure warning");
  });

  it("keeps quick buttons mounted on timestamp-only polls and refreshes approval badges", () => {
    const { api, ctx, elements } = loadCockpit();
    const root = elements.get("homeCockpit");
    const approvals = () => collectByAttr(root, "data-home-nav").find((b) => b.getAttribute("data-home-nav") === "approvals");
    api.render({});
    const original = approvals();
    assert.ok(original);
    api.render({ generated_at: "2026-12-30T10:15:00Z" });
    assert.equal(approvals(), original);
    assert.equal(elements.get("homeCockpitUpdated").textContent, "Updated 10:15");
    ctx.__fwHomeCockpitAux.approvals = { requests: [{ state: "waiting_for_input" }] };
    api.render({});
    assert.equal(approvals().children.at(-1).textContent, "1");
  });

  it("shows live prompt counts and legacy arrays only while connected", () => {
    const { api } = loadCockpit();
    for (const [active_prompts, expected] of [[3, "3"], [0, "0"], [[{}, {}], "2"], [null, "Unknown"], [-1, "Unknown"]]) {
      assert.equal(api.buildModel({ active_prompts }, {}, true).workers.promptsText, expected);
    }
    assert.equal(api.buildModel({ active_prompts: 3 }, {}, false).workers.promptsText, "Unknown");
  });

  it("omits incomplete RAM figures and distinguishes missing prompts from zero", () => {
    const { api, elements } = loadCockpit();
    const model = api.buildModel({ hardware: { ram: { used_pct: 41, total_gb: 64 } } }, {}, true);
    assert.equal(model.fleet.ramText, "41%");
    for (const [data, tone] of [[{}, "unknown"], [{ active_prompts: [] }, "neutral"]]) {
      api.render(data);
      const rows = elements.get("homeCockpit").children[1].children.flatMap((card) => card.children);
      const row = rows.find((node) => node.firstChild?.textContent === "Active prompts");
      assert.ok(row.children[1].className.includes("is-" + tone));
    }
  });

  it("wires all 9 quick-access buttons to real navigation targets with zero dead links", () => {
    const { api, elements, calls } = loadCockpit();
    assert.deepEqual(
      Array.from(api.HOME_QUICK_ACCESS, (x) => x.label),
      ["Chats", "Fleet", "Usage", "Backlog", "Schedules", "Approvals", "Peers", "Settings", "Doctor"],
    );
    api.render(null);
    const buttons = collectByAttr(elements.get("homeCockpit"), "data-home-nav");
    assert.equal(buttons.length, 9);
    for (const btn of buttons) btn.click();

    assert.deepEqual(calls.switchTab, ["chats", "fleet", "usage", "work", "fleet", "work", "work"]);
    assert.deepEqual(calls.switchFleetSub, ["schedules"]);
    assert.equal(elements.get("backlogPanel").scrolled, true);
    assert.equal(elements.get("fwApprovalInbox").open, true);
    assert.equal(elements.get("fwApprovalInbox").scrolled, true);
    assert.equal(elements.get("peerNodes").open, true);
    assert.equal(elements.get("peerNodes").scrolled, true);
    assert.deepEqual(calls.openSettings, ["default"]);
    assert.equal(calls.openSetup, 1);
  });

  it("uses XSS-safe DOM rendering without innerHTML", () => {
    const slice17 = PART_17;
    assert.doesNotMatch(slice17, /\binnerHTML\b|\bouterHTML\b|document\.write/);
    const { api, ctx, elements } = loadCockpit();
    const payload = '<img src=x onerror="alert(1)">';
    ctx.__fwHomeCockpitAux.localLlm = { status: "running", model_name: payload };
    api.render({ generated_at: "2026-12-30T10:15:00Z" });
    const rendered = collectText(elements.get("homeCockpit"));
    assert.ok(rendered.includes(payload), "untrusted model name must stay escaped as literal text");
  });

  it("skips aux polling when document is hidden, tab is not Home, or demo mode is active", async () => {
    const hidden = loadCockpit({ hidden: true });
    await hidden.api.refreshAux(true);
    assert.equal(hidden.calls.fetch.length, 0);

    const otherTab = loadCockpit({ tab: "fleet" });
    await otherTab.api.refreshAux(true);
    assert.equal(otherTab.calls.fetch.length, 0);

    const demo = loadCockpit({ demo: true });
    await demo.api.refreshAux(true);
    assert.equal(demo.calls.fetch.length, 0);
  });

  it("keeps Home Cockpit CSS free of hardcoded colors and !important custom properties across all 4 styles", () => {
    const idx = OVERVIEW_CSS.indexOf(HC_CSS_MARKER);
    assert.ok(idx >= 0, "missing Home Cockpit CSS section in overview-extras.css");
    const css = OVERVIEW_CSS.slice(idx).replace(/\/\*[\s\S]*?\*\//g, "");

    assert.doesNotMatch(css, /#[0-9a-fA-F]{3,8}\b/, "Home Cockpit CSS must not hardcode hex colors");
    assert.doesNotMatch(css, /\b(?:rgba?|hsla?)\s*\(/i, "Home Cockpit CSS must not hardcode rgb/hsl literals");
    assert.doesNotMatch(css, /--[a-zA-Z0-9_-]+\s*:[^;{}]*!important/, "Home Cockpit CSS must not use !important on custom properties");

    for (const style of ["gallery", "instrument", "glass", "material"]) {
      assert.match(css, new RegExp(`data-design-theme="${style}"`), `missing UI style rule for ${style}`);
    }
    assert.match(css, /@media\s*\(\s*forced-colors:\s*active\s*\)/);
    assert.match(css, /@media\s*\(\s*prefers-reduced-motion:\s*reduce\s*\)/);
  });

  it("filters delegates by active states and fails closed to Unknown on unknown or missing states", () => {
    const { api } = loadCockpit();
    const filtered = api.buildModel(
      {},
      {
        delegates: {
          delegates: [
            { state: "starting" },
            { state: "queued" },
            { state: "running" },
            { state: "working" },
            { state: "pending" },
            { state: "in_progress" },
            { state: "completed" },
            { state: "failed" },
            { state: "cancelled" },
            { state: "blocked" },
            { state: "no_change" },
            { state: "continued" },
          ],
        },
      },
      true,
    );
    assert.equal(filtered.workers.delegates, 6);
    assert.equal(filtered.workers.delegatesText, "6");

    const unknownState = api.buildModel({}, { delegates: { delegates: [{ state: "running" }, { state: "mystery" }] } }, true);
    assert.equal(unknownState.workers.delegates, null);
    assert.equal(unknownState.workers.delegatesText, "Unknown");

    const missingState = api.buildModel({}, { delegates: { delegates: [{ state: "working" }, {}] } }, true);
    assert.equal(missingState.workers.delegates, null);
    assert.equal(missingState.workers.delegatesText, "Unknown");
  });

  it("clears aux telemetry and __fwColabRuntime to Unknown/Unavailable when disconnected or in demo mode", () => {
    const auxData = {
      peers: { peers: [{ status: "online" }], config_sync: { status: "in_sync" } },
      approvals: { requests: [{ state: "waiting_for_input" }] },
      delegates: { delegates: [{ state: "running" }] },
      colab: { status: "running", gpu_tier: "a100" },
      localLlm: { status: "running", model_name: "qwen" },
      doctor: { memory: { level: "ok" }, disk: { level: "ok" } },
    };
    for (const opts of [{ liveFetchErr: new Error("offline") }, { cached: true }, { demo: true }]) {
      const { api, ctx, elements } = loadCockpit(opts);
      Object.assign(ctx.__fwHomeCockpitAux, auxData);
      ctx.__fwColabRuntime = { status: "running", gpu_tier: "l4" };
      ctx.__fwGetPendingSecrets = () => [{ id: "sec-1" }];
      api.render({ generated_at: "2026-12-30T10:15:00Z" });
      const text = collectText(elements.get("homeCockpit"));
      assert.ok(!text.includes("A100"), "stale colab tier leaked when disconnected");
      assert.ok(!text.includes("L4"), "stale __fwColabRuntime tier leaked when disconnected");
      assert.ok(!text.includes("qwen"), "stale local LLM model leaked when disconnected");
      assert.ok(!text.includes("1/1 linked"), "stale peers leaked when disconnected");
    }

    const direct = loadCockpit();
    direct.ctx.__fwColabRuntime = { status: "running", gpu_tier: "l4" };
    const m = direct.api.buildModel({}, auxData, false);
    assert.equal(m.fleet.peersText, "Unavailable");
    assert.equal(m.workers.delegatesText, "Unknown");
    assert.equal(m.workers.approvalsText, "Unknown");
    assert.equal(m.compute.colabText, "Unavailable");
    assert.equal(m.compute.llmText, "Unavailable");
    assert.equal(m.compute.docText, "Unavailable");
  });

  it("aligns pending approvals count with pending secrets and T3 approvals without fabricating 0", () => {
    const { api, ctx } = loadCockpit();
    ctx.__fwGetPendingSecrets = () => [{ id: "s1" }, { id: "s2" }];
    const combined = api.buildModel(
      {},
      {
        approvals: {
          requests: [{ state: "waiting_for_input" }, { state: "approved" }],
          t3: { status: "ok", items: [{ id: "t1" }] },
        },
      },
      true,
    );
    assert.equal(combined.workers.approvals, 4);
    assert.equal(combined.workers.approvalsText, "4");

    const t3Unavailable = api.buildModel(
      {},
      {
        approvals: {
          requests: [{ state: "waiting_for_input" }],
          t3: { status: "unavailable", items: [] },
        },
      },
      true,
    );
    assert.equal(t3Unavailable.workers.approvals, null);
    assert.equal(t3Unavailable.workers.approvalsText, "Unknown");
  });

  it("keeps approvals Unknown while connected when runtime requests failed to load", () => {
    const { api, ctx, elements } = loadCockpit();
    for (const secrets of [[], [{ id: "s1" }]]) {
      ctx.__fwGetPendingSecrets = () => secrets;
      for (const approvals of [null, undefined, {}, { t3: { status: "ok", items: [] } }]) {
        const { workers } = api.buildModel({}, { approvals }, true);
        assert.equal(workers.approvals, null);
        assert.equal(workers.approvalsText, "Unknown");
      }
    }

    ctx.__fwGetPendingSecrets = () => [];
    const row = () => {
      const html = collectText(elements.get("homeCockpit"));
      return html.slice(html.indexOf("Pending approvals")).slice(0, 40);
    };
    ctx.__fwHomeCockpitAux.approvals = null;
    api.render({ generated_at: "2026-12-30T10:15:00Z" });
    assert.match(row(), /^Pending approvals\s*Unknown/);

    // A successful empty reply is a real zero.
    ctx.__fwHomeCockpitAux.approvals = { requests: [] };
    api.render({ generated_at: "2026-12-30T10:16:00Z" });
    assert.match(row(), /^Pending approvals\s*0/);
  });

  it("reveals Backlog panel cleanly when navigated from Home in default mode", () => {
    const { api, elements, calls } = loadCockpit({ mode: "default", dataMode: "default" });
    const panel = elements.get("backlogPanel");
    assert.equal(panel.classList.contains("is-hc-revealed"), false);
    assert.equal(api.navigate("backlog"), true);
    assert.deepEqual(calls.switchTab, ["work"]);
    assert.equal(panel.classList.contains("is-hc-revealed"), true);
    assert.equal(panel.scrolled, true);
    assert.match(OVERVIEW_CSS, /\[data-mode="default"\]\s+#backlogPanel\.is-hc-revealed\s*\{\s*display:\s*block\s*!important;\s*\}/);
  });

  it("contains zero raw /v1/ or /api/ route literals in the Home Cockpit code", () => {
    const slice16 = PART_16.slice(PART_16.indexOf("  function navigateHomeTarget"));
    const slice17 = PART_17;
    assert.doesNotMatch(slice16, /["'`]\/(?:v1|api)\//, "raw route literal found in 16-render-companion-widget.js cockpit slice");
    assert.doesNotMatch(slice17, /["'`]\/(?:v1|api)\//, "raw route literal found in 17-render-overview-status.js cockpit slice");
  });

  it("evaluates 17-render-overview-status.js standalone without throwing when HOME_QUICK_ACCESS is undefined", () => {
    const root = createFakeEl("div", "homeCockpit");
    const updated = createFakeEl("span", "homeCockpitUpdated");
    const elements = new Map([["homeCockpit", root], ["homeCockpitUpdated", updated]]);
    const ctx = vm.createContext({
      document: {
        hidden: false,
        documentElement: { getAttribute: () => null, setAttribute: () => {} },
        createElement: (tag) => createFakeEl(tag),
        createElementNS: (_ns, tag) => createFakeEl(tag),
        getElementById: (id) => elements.get(id) || null,
        addEventListener: () => {},
      },
      state: { tab: "home", mode: "engineer" },
      liveData: null,
      liveFetchErr: null,
      liveUsingCachedSnapshot: false,
      fwDemoActive: () => false,
      $: (id) => elements.get(id) || null,
      fmtDurShort: (s) => `${Math.floor(s / 60)}m`,
      fmtClockShort: () => "10:15",
      fwVisibleInterval: () => {},
      fetch: async () => ({ ok: false, json: async () => null }),
      AbortSignal: globalThis.AbortSignal,
      Date, Object, Array, Number, String, Boolean, Math, Promise, Set, Map,
    });
    ctx.window = ctx;
    ctx.addEventListener = () => {};
    const slice17 = PART_17;
    assert.doesNotThrow(() => vm.runInContext(slice17, ctx, { filename: "17-render-overview-status-standalone.js" }));
    assert.deepEqual(Array.from(ctx.window.fwHomeCockpit.HOME_QUICK_ACCESS), []);
    assert.equal(ctx.window.fwHomeCockpit.navigate("backlog"), false);
    assert.doesNotThrow(() => ctx.window.fwHomeCockpit.render(null));
  });

  it("allocates quick-access buttons once across 100 meter updates with preserved focus and 0 -> 3 -> 0 badge transitions", () => {
    const { api, ctx, elements, calls, document } = loadCockpit();
    const root = elements.get("homeCockpit");
    const buttons = () => collectByAttr(root, "data-home-nav");
    const approvalsBtn = () => buttons().find((b) => b.getAttribute("data-home-nav") === "approvals");

    // 1. Empty initial render allocates 9 quick buttons once.
    api.render(null);
    const initialButtons = buttons();
    assert.equal(initialButtons.length, 9);
    const buttonAllocsAfterMount = calls.createEl.filter((t) => t === "button").length;
    assert.equal(buttonAllocsAfterMount, 9);
    initialButtons[5].focus();
    assert.equal(document.activeElement, initialButtons[5]);
    assert.equal(approvalsBtn().children.length, 2, "0 approvals => no badge");

    // 2. 100 live meter updates reuse the exact same button DOM nodes and keep focus.
    for (let i = 1; i <= 100; i++) {
      api.render({
        generated_at: "2026-12-30T10:15:00Z",
        providers: {
          claude: { ok: true, session_pct: i % 99, weekly_pct: 50, session_left_s: 3600 },
          codex: { ok: true, session_pct: (i * 2) % 99, weekly_pct: 40, weekly_left_s: 7200 },
          gemini: { ok: true, session_pct: (i * 3) % 99, weekly_pct: 30, session_left_s: 1800 },
        },
      });
    }
    assert.equal(calls.createEl.filter((t) => t === "button").length, 9, "must not reallocate buttons across 100 meter updates");
    buttons().forEach((b, idx) => assert.equal(b, initialButtons[idx]));
    assert.equal(document.activeElement, initialButtons[5]);
    assert.ok(collectText(root).includes("5h 1%"), "pulse text updated in place");

    // 3. Approval badge transitions 0 -> 3 -> 0 without reallocating buttons.
    ctx.__fwHomeCockpitAux.approvals = {
      requests: [{ state: "waiting_for_input" }, { state: "waiting_for_input" }, { state: "waiting_for_input" }],
    };
    api.render({ generated_at: "2026-12-30T10:16:00Z" });
    assert.equal(approvalsBtn(), initialButtons[5]);
    assert.equal(approvalsBtn().children.length, 3);
    assert.equal(approvalsBtn().children[2].textContent, "3");

    ctx.__fwHomeCockpitAux.approvals = { requests: [] };
    api.render({ generated_at: "2026-12-30T10:17:00Z" });
    assert.equal(approvalsBtn(), initialButtons[5]);
    assert.equal(approvalsBtn().children.length, 2, "0 approvals removes badge");
    assert.equal(calls.createEl.filter((t) => t === "button").length, 9);
    assert.equal(document.activeElement, initialButtons[5]);
  });

  it("gates burn-goals 30s re-renders while document.hidden and refreshes once on visibilitychange", (t) => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const burnSrc = readLf("web/assets/bundles/w4-controls-suite/03b-burn-goals.js");
    const docListeners = new Map();
    let renderClears = 0;
    const doc = {
      hidden: true,
      addEventListener(type, fn) { docListeners.set(type, fn); },
      removeEventListener(type, fn) { if (docListeners.get(type) === fn) docListeners.delete(type); },
    };
    const makeNode = (tag) => {
      const node = createFakeEl(tag);
      node.isConnected = true;
      node.value = "";
      return node;
    };
    const rootWin = {
      document: doc,
      setTimeout,
      clearTimeout,
      fetch: async () => ({ ok: false, json: async () => null }),
    };
    const ctx = vm.createContext({
      root: rootWin,
      cfg: { toggleUrl: "/v1/toggles" },
      MODEL_CATALOG: [],
      CONTROL_RE: /[\u0000-\u001f]/,
      isObj: (v) => Boolean(v && typeof v === "object" && !Array.isArray(v)),
      isDemo: () => false,
      lsGet: () => null,
      lsSet: () => {},
      ensureStyle: () => {},
      hashBase36: () => "test",
      clear: (el) => {
        if (el && el._isBurnList) renderClears += 1;
        if (el && Array.isArray(el.children)) el.children.length = 0;
      },
      h: (tag, attrs, children) => {
        const node = makeNode(tag);
        if (attrs && attrs.class === "fw4-stack" && !children) node._isBurnList = true;
        if (Array.isArray(children)) children.forEach((c) => node.appendChild(c));
        return node;
      },
      Date, Object, Array, Number, String, Boolean, Math, Set, Promise, RegExp, JSON,
    });
    vm.runInContext(burnSrc + "\nthis.mountBurnTimeGoals = mountBurnTimeGoals;", ctx);
    const container = makeNode("div");
    const handle = ctx.mountBurnTimeGoals(
      container,
      { codex: { enabled: true, mode: "by_deadline", target_reset_at: new Date(Date.now() + 3600000).toISOString(), target_pct: 95 } },
      { codex: { status: "burning", remaining_secs: 3600 } },
      [],
    );
    assert.equal(renderClears, 1, "initial mount renders once");
    t.mock.timers.tick(90000);
    assert.equal(renderClears, 1, "hidden document skips 30s re-renders");

    doc.hidden = false;
    docListeners.get("visibilitychange")?.();
    assert.equal(renderClears, 2, "unhiding refreshes once immediately");

    t.mock.timers.tick(30000);
    assert.equal(renderClears, 3, "visible document resumes 30s cadence");

    handle.el.isConnected = false;
    t.mock.timers.tick(60000);
    assert.equal(renderClears, 3, "disconnected card stops timer");
    assert.equal(docListeners.has("visibilitychange"), false, "disconnected card removes listener");
  });
});
