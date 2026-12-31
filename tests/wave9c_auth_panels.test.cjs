"use strict";
// Focused regression tests for Wave 9C findings (#9, #10, #11, #26, #27).
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const rootDir = path.join(__dirname, "..");
const html = require("./support/web_page.cjs").dashboardPage();
const routeLoader = {
  filename: path.join(rootDir, "web", "index.html"),
  importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
};
const fleetGraphSrc = fs.readFileSync(path.join(rootDir, "web", "assets", "fleet_graph.js"), "utf8");

function between(startMarker, endMarker, from = 0) {
  const s = html.indexOf(startMarker, from);
  const e = html.indexOf(endMarker, s);
  assert.ok(s >= 0 && e > s, `missing slice ${startMarker} -> ${endMarker}`);
  return html.slice(s, e);
}

test("#9 Safety Live Team Gate Pools stays visible inside details and hydrates on expand", () => {
  const initSafety = between("function initSafety()", "function moveGroups()");
  assert.doesNotMatch(initSafety, /safety-team-gate[\s\S]*?\.hidden\s*=\s*true/);
  assert.match(initSafety, /safeGate\.hidden\s*=\s*false/);
  assert.match(html, /\$\("fwSafetyTeamGateDetails"\)\.addEventListener\("toggle"/);
});

test("#10 Pro Routing Rules verify daemon persistence and block writes cleanly when unhydrated", async () => {
  const ux5 = html.indexOf('<script id="fwUx5Script">');
  const refreshSrc = between("function refresh(note, tone)", "function settle(ev)", ux5);
  assert.match(refreshSrc, /waiting\s*=\s*!hydrated\s*&&\s*dirty\.length\s*>\s*0/);
  const onAppliedSrc = between("function onApplied(", "function initEngine()", html.indexOf("let rules = DEFAULT_RULES"));
  assert.match(onAppliedSrc, /daemon did not persist routing rules/);
  const serverTogglesSrc = between("function serverToggles()", "function initTokenEconomics()");
  assert.match(serverTogglesSrc, /credentials:\s*"same-origin"/);
  assert.match(serverTogglesSrc, /if\s*\(!t\)\s*serverTogglesPromise\s*=\s*null/);
  const postTogglesSrc = between("async function postToggles(", "function queueToggles(", ux5);
  assert.match(postTogglesSrc, /credentials:\s*"same-origin"/);
});

test("#11 App & Connection removes hardcoded v4.0.0 and misleading updater fallback", async () => {
  assert.doesNotMatch(html, /v4\.0\.0/);
  assert.doesNotMatch(html, /Wave C \/v1\/updater\/check not active yet/);

  const ids = {};
  const mk = (id, text = "") => (ids[id] = {
    id, textContent: text, className: "", title: "", hidden: false, disabled: false,
    handlers: {}, children: [],
    addEventListener(type, fn) { this.handlers[type] = fn; },
    replaceChildren(...nodes) { this.children = nodes; this.textContent = nodes.map(n => n.textContent || "").join(""); },
    async click() { if (this.handlers.click) await this.handlers.click(); }
  });
  for (const id of [
    "fwCheckUpdatesBtn", "fwAppConnStatus", "fwUpdaterCurrentTag", "fwUpdaterLatestTag",
    "fwUpdaterShaTag", "fwUpdaterRollbackTag", "fwUpdaterStateTag",
    "fwRemoveUpdaterBtn", "fwRestoreUpdaterBtn", "fwUpdaterRemoveConfirm",
    "fwConfirmRemoveUpdaterBtn", "fwCancelRemoveUpdaterBtn",
    "settingsCoreBundledStatus", "coreBundledStatus"
  ]) mk(id, id === "fwUpdaterCurrentTag" ? "—" : "");

  const toasts = [];
  const updaterStart = html.indexOf("const checkUpdBtn = document.getElementById(\"fwCheckUpdatesBtn\");", html.indexOf("WAVE C: GitHub Repo Auto-Updater"));
  const updaterEnd = html.indexOf("// TRANSPARENCY: Backing File Info", updaterStart);
  assert.ok(updaterStart > 0 && updaterEnd > updaterStart);

  let mode = "health_fallback";
  const ctx = vm.createContext({
    window: { location: { origin: "http://127.0.0.1:39180" } },
    document: {
      getElementById: id => ids[id] || null,
      createElement: () => ({ href: "", textContent: "", style: {} }),
      createTextNode: text => ({ textContent: text })
    },
    toast: msg => toasts.push(msg),
    encodeURIComponent,
    async apiJson(url, opts) {
      if (mode === "health_fallback") {
        if (url === "/v1/updater/status") return { ok: false, status: 503, error: "updater_unavailable" };
        if (url === "/v1/health") return { ok: true, status: 200, data: { ok: true, version: "0.4.0" } };
      }
      if (mode === "check_502") {
        if (url === "/v1/updater/check" && opts?.method === "POST") {
          return { ok: false, status: 502, data: { error: { code: "github_unreachable" } } };
        }
      }
      if (mode === "newer_installed") {
        return { ok: true, data: { current_version: "0.5.0", latest_version: "v0.4.0", update_available: false,
          sha256: "123456789abcdef0", rollback_binary_sha256: "deadbeef" } };
      }
      if (mode === "check_ok") {
        if (url === "/v1/updater/check" && opts?.method === "POST") {
          return { ok: true, status: 200, data: { current_version: "0.4.0", latest_version: "0.4.0", update_available: false, rollback_binary_sha256: "abcdef0123456789" } };
        }
      }
      return { ok: false, status: 404 };
    }
  });
  vm.runInContext(html.slice(updaterStart, updaterEnd) + "\nthis.refreshUpdaterStatus = refreshUpdaterStatus;", ctx, routeLoader);

  await ctx.refreshUpdaterStatus();
  assert.equal(ids.fwUpdaterCurrentTag.textContent, "v0.4.0");
  assert.match(ids.settingsCoreBundledStatus.textContent, /fw-core v0\.4\.0/);

  assert.match(ids.settingsCoreBundledStatus.textContent, /Local IPC unverified.*Cloud relay unknown/);
  assert.equal(ids.coreBundledStatus.textContent, "");
  delete ids.settingsCoreBundledStatus;
  await ctx.refreshUpdaterStatus();
  assert.match(ids.coreBundledStatus.textContent, /Local IPC unverified.*Cloud relay unknown/);
  assert.doesNotMatch(html, /Local IPC ready|Zero cloud relay/);

  mode = "check_502";
  await ids.fwCheckUpdatesBtn.click();
  assert.match(ids.fwAppConnStatus.textContent, /Update check failed \(github_unreachable\)/);
  assert.doesNotMatch(ids.fwAppConnStatus.textContent, /Up to date|v4\.0\.0/i);

  mode = "check_ok";
  await ids.fwCheckUpdatesBtn.click();
  assert.match(ids.fwAppConnStatus.textContent, /Current v0\.4\.0 matches GitHub release v0\.4\.0/);
  assert.equal(ids.fwUpdaterShaTag.textContent, "—");
  assert.equal(ids.fwUpdaterRollbackTag.textContent, "abcdef012345");
  assert.doesNotMatch(ids.fwAppConnStatus.textContent, /abcdef|SHA256/);
  mode = "newer_installed";
  await ids.fwCheckUpdatesBtn.click();
  assert.match(ids.fwAppConnStatus.textContent, /Current v0\.5\.0 .*GitHub release v0\.4\.0 .*No update available/);
  assert.doesNotMatch(ids.fwAppConnStatus.textContent + toasts.at(-1), /matches|deadbeef/);
  assert.equal(ids.fwUpdaterShaTag.textContent, "123456789abc…");
});

test("#26 Inbox merges Wake Inbox events, preserves persisted acks, and switches to inbox tab", () => {
  const normAndInbox = between("function fwNormalizeWorktrees(", "function getInboxUnreadCount()");
  const buildLiveInboxSrc = between("function buildLiveInbox(data)", "function buildLiveMachines(data)");
  const storage = new Map();
  const ctx = vm.createContext({
    INBOX_STORAGE_KEY: "fw_live_inbox_v1",
    window: { localStorage: { getItem: k => storage.get(k) ?? null, setItem: (k, v) => storage.set(k, v) } },
    state: {
      inboxFilter: "all",
      inboxItems: [{ id: "wake-9", unread: false, status: "approved" }],
      inboxAcks: {},
      wakeInboxEvents: [{ sequence: 9, kind: "pr_conflict", thread_id: "thr_9", summary: "PR #12 conflict" }]
    },
    fmtClockShort: () => "12:00",
    fmtPctOrUnknown: v => String(v),
    fmtDurShort: v => String(v),
    openPrView: () => ({ conflicts: [] })
  });
  vm.runInContext(normAndInbox + "\n" + buildLiveInboxSrc, ctx);
  ctx.saveInbox();
  ctx.state.inboxItems = [];
  ctx.state.inboxAcks = {};
  ctx.loadInbox();
  const built = ctx.buildLiveInbox({ providers: { gemini: { ok: true } } });
  const wakeItem = built.find(i => i.id === "wake-9");
  assert.ok(wakeItem, "wake inbox event should populate Important Inbox");
  assert.equal(wakeItem.unread, false, "persisted read ack should survive reload");
  assert.equal(wakeItem.status, "approved", "persisted decision status should survive reload");
  assert.match(html, /window\.__fwOpenRightDrawer\("inbox"\)/);
  assert.match(html, /next === "inbox" && typeof window\.__fwRefreshInbox === "function"/);
});

test("#27 Worktree normalizer and fleet_graph handle {ok, items, total_count}, partial scans, and unknown != 0", () => {
  const normSrc = between("function fwNormalizeWorktrees(", "function saveInbox()");
  const ctx = vm.createContext({ window: {} });
  vm.runInContext(normSrc, ctx);
  const norm = x => JSON.parse(JSON.stringify(ctx.window.fwNormalizeWorktrees(x)));

  assert.deepEqual(norm({ ok: true, total_count: 19, items: [{ name: "a" }] }), { items: [{ name: "a" }], total: 19, partial: false, unavailable: false });
  assert.deepEqual(norm([{ name: "b" }]), { items: [{ name: "b" }], total: 1, partial: false, unavailable: false });
  assert.deepEqual(norm({ ok: false, total_count: 2, items: [{ name: "p" }] }), { items: [{ name: "p" }], total: 2, partial: true, unavailable: false });
  assert.deepEqual(norm({ ok: false, total_count: 0, items: [] }), { items: null, total: null, partial: false, unavailable: true });
  assert.deepEqual(norm(null), { items: null, total: null, partial: false, unavailable: true });

  const fgCtx = vm.createContext({
    Date, Math, Map, Set, Array, Object, Number, String, isFinite,
    document: { createElementNS: () => ({}), getElementById: () => null }
  });
  vm.runInContext(fleetGraphSrc + "\nthis.createFleetGraph = createFleetGraph;", fgCtx);
  const fg = fgCtx.createFleetGraph({
    $: () => null, esc: s => String(s), num: v => typeof v === "number" && isFinite(v) ? v : null,
    unknown: v => v == null ? "Unknown" : String(v), reducedMotion: () => true, kick: () => {},
    getMount: () => null, CFG: { agentActiveMin: 30, msPerMin: 60000, perBucketMax: 8, shippedMax: 5 },
    KIND_LABEL: { provider: "Providers", agent: "Agents", pr: "PRs", gate: "Gates", shipped: "Shipped" },
    KIND_COLOR: {}, FWX_W3_DEMO: false, state: { data: null }
  });

  const nowIso = new Date().toISOString();
  const okMetrics = fg.metrics({
    generated_at: nowIso,
    worktrees: { ok: true, total_count: 3, items: [{ name: "wt1", modified_at: nowIso }] },
    gate_queue: { available: true, running: [], queued: [] }
  });
  assert.equal(okMetrics.agents, 1);
  assert.equal(okMetrics.concurrency, null, "truncated scans cannot establish exact concurrency");
  const metric = (wt, running = []) => fg.metrics({ generated_at: nowIso, worktrees: wt,
    gate_queue: { available: true, running, queued: [] } });
  assert.equal(metric({ ok: false, items: [{ modified_at: nowIso }] }).concurrency, null);
  assert.equal(metric({ ok: false, items: [] }, [{}]).concurrency, null);
  assert.equal(metric({ ok: true, items: [] }).concurrency, 0);
  assert.equal(metric({ ok: true, items: [{ modified_at: nowIso }] }, [{}]).concurrency, 2);

  const failMetrics = fg.metrics({
    generated_at: nowIso,
    worktrees: { ok: false, total_count: 0, items: [] },
    gate_queue: { available: true, running: [], queued: [] }
  });
  assert.equal(failMetrics.agents, null, "unavailable worktrees must report null, never 0");
});

test("Pro routing accepts only a complete ordered echo, including deletes", () => {
  const ctx = vm.createContext({
    rules: [], routingSaved: false, savedRefill: {}, store: { set() {} }, CFG: {},
    renderRules() {}, writeRulesHidden() {}, sanitizeRules: rows => rows
  });
  vm.runInContext(between("function onApplied(", "function initEngine()", html.indexOf("let rules = DEFAULT_RULES")), ctx);
  const row = { id: "r1", name: "one", primary: "a", enabled: true, task_match: "docs",
    fallbacks: ["b", "c"], offload: null, priority: 10 };
  const apply = (saved, sent = [row]) => ctx.onApplied({ ok: true, toggles: { auto_routing_rules: saved } },
    { routing_rules: sent, engine_settings: {} }, true).ok;
  assert.ok(apply([{ tier: "simple" }, { ...row, fallbacks: [...row.fallbacks] }]));
  for (const key of Object.keys(row)) {
    const copy = { ...row };
    delete copy[key];
    assert.equal(apply([copy]), false, key);
  }
  for (const patch of [{ fallbacks: ["c", "b"] }, { priority: 11 }, { enabled: false }, { offload: "b" }, { task_match: "code" }]) {
    assert.equal(apply([{ ...row, ...patch }]), false);
  }
  assert.equal(apply([row], [row, { ...row, id: "r2" }]), false);
  assert.equal(apply(undefined, []), false);
  assert.equal(apply([row], []), false);
  assert.equal(apply([], []), true);
});

test("Wake inbox follows the daemon cursor, renders emitted_at and flags failed refreshes", async () => {
  const calls = [], nodes = [], replies = [];
  const state = { inboxItems: [], inboxFilter: "unread" };
  const ctx = vm.createContext({
    window: { fwPrivateFetch: async url => { calls.push(url); return replies.shift(); } },
    fwDemoActive: () => false, state, liveData: { providers: { gemini: { ok: true } } },
    fmtClockShort: t => t, openPrView: () => ({ conflicts: [] }),
    $: id => id === "inboxList" ? { appendChild: n => nodes.push(n) } : null,
    document: { querySelectorAll: () => [], createElement: () => ({ setAttribute() {} }) }
  });
  vm.runInContext(between("function getInboxUnreadCount()", "  window.__fwRefreshInbox") +
    between("function buildLiveInbox(data)", "function buildLiveMachines(data)"), ctx, routeLoader);
  const page = inbox => ({ ok: true, json: async () => ({ inbox }) });
  replies.push(page({ events: Array.from({ length: 15 }, (_, i) => ({ sequence: i + 1 })), has_more: true, next_since: 15 }),
    page({ events: [{ sequence: 16, emitted_at: "2026-12-15T06:00:00Z", timestamp: "wrong" }] }));
  await ctx.refreshWakeInbox();
  assert.match(calls[1], /[?&]since=15/);
  assert.equal(state.wakeInboxEvents.length, 15);
  assert.equal(ctx.buildLiveInbox(ctx.liveData)[0].time, "2026-12-15T06:00:00Z");
  replies.push(page({ events: [], has_more: true, next_since: 0 }));
  await ctx.refreshWakeInbox();
  assert.equal(state.wakeInboxError, "invalid_cursor");
  assert.equal(state.wakeInboxEvents.at(-1).sequence, 16);
  replies.push({ ok: false, status: 503 });
  state.wakeInboxEvents = [];
  await ctx.refreshInboxDrawer(false);
  assert.equal(nodes.length, 1);
  assert.match(nodes[0].textContent, /Wake inbox refresh failed .*HTTP 503/);
  assert.doesNotMatch(nodes[0].textContent, /All caught up/);
});

test("Inbox acknowledgements stay with the exact conflicting PRs and event", () => {
  const state = { inboxItems: [], inboxAcks: { "live-pr-conflicts": { unread: false, status: "approved" } } };
  const ctx = vm.createContext({ window: {}, state, openPrView: conflicts => ({ conflicts }), fmtClockShort: t => t });
  vm.runInContext(between("function saveInbox()", "function getInboxUnreadCount()") +
    between("function buildLiveInbox(data)", "function buildLiveMachines(data)"), ctx);
  const pr = (number, headRefOid) => ({ number, headRefOid, mergeable: "CONFLICTING" });
  const build = (...open_prs) => ctx.buildLiveInbox({ providers: { gemini: { ok: true } }, open_prs });
  const first = build(pr(1, "a"))[0];
  assert.equal(first.status, "pending");
  state.inboxItems = [{ ...first, unread: false, status: "approved" }];
  ctx.saveInbox();
  state.inboxItems = [];
  assert.equal(build(pr(1, "a"))[0].status, "approved");
  for (const rows of [[pr(1, "b")], [pr(2, "a")], [pr(1, "a"), pr(2, "b")]]) {
    const fresh = build(...rows)[0];
    assert.equal(fresh.unread, true);
    assert.equal(fresh.status, "pending");
  }
  state.wakeInboxEvents = [{ sequence: 1, emitted_at: "first" }];
  state.inboxItems = [{ ...build()[0], unread: false }];
  state.wakeInboxEvents = [{ sequence: 1, emitted_at: "second" }];
  assert.equal(build()[0].unread, true);
});

test("Orbit and thinking pipeline distinguish missing, empty, partial and truncated worktree scans", () => {
  const pipeline = fs.readFileSync(path.join(rootDir, "web/assets/orch_thinking_pipeline.js"), "utf8");
  const ctx = vm.createContext({ window: {}, document: { getElementById: () => null } });
  vm.runInContext(between("function fwNormalizeWorktrees(", "function saveInbox()") +
    pipeline.slice(pipeline.indexOf("function isLiveRunningState("), pipeline.indexOf("function syncFloatingAgentPill(")) +
    'function orbit(wtInfo) { const setN = (_, data) => this.reading = data;\n' +
    between("const wtLabel = worktreeCountLabel(wtInfo);", 'setN("watchdog",', html.indexOf("function applyLiveToOrbit(")) + '}', ctx);
  for (const [ok, total_count, items, label, status, sub] of [
    [false, 0, [], "?", "UNKNOWN", "Worktrees unavailable"],
    [true, 0, [], "0", "IDLE", "0 worktrees"],
    [false, 3, [{}], "3+", "PARTIAL", "3+ worktrees"],
    [true, 19, [{}], "19", "ACTIVE", "19 worktrees"]
  ]) {
    const worktrees = { ok, total_count, items };
    ctx.window.liveData = { worktrees };
    ctx.orbit(ctx.fwNormalizeWorktrees(worktrees));
    assert.equal(ctx.reading.status, status);
    assert.equal(ctx.reading.loadText, label + " wt");
    assert.equal(ctx.buildStageStates().stages.find(s => s.id === "agents").sub, sub);
  }
});

test("Project stages and swimlanes keep failed worktree scans distinct from empty results", () => {
  const ctx = vm.createContext({ window: {}, pmMergedPulseUntil: 0, pmLastMergedCount: null, host: {} });
  vm.runInContext(between("function fwNormalizeWorktrees(", "function saveInbox()") +
    between("function buildPmStages(", "window.renderPmAnimatedFlowchart = function renderPmAnimatedFlowchart") +
    "function swim(wtInfo, projectRows = []) {\n" + between("const scanNote = wtInfo.unavailable", "// By Provider mode"), ctx);
  const stage = worktrees => ctx.buildPmStages({ worktrees }).find(s => s.id === "progress");
  const failed = { ok: false, items: [], total_count: 0 };
  assert.equal(stage(failed).count, null);
  ctx.swim(ctx.fwNormalizeWorktrees(failed));
  assert.match(ctx.host.innerHTML, /Worktree scan unavailable/);
  assert.equal(stage({ ok: true, items: [] }).count, 0);
  assert.equal(stage({ ok: true, items: [{}], total_count: 20 }).count, 20);
  assert.equal(stage({ ok: false, items: [{}] }).partial, true);
});

test("Project stages distinguish unavailable snapshots from confirmed zero PRs and merges", () => {
  const ctx = vm.createContext({window: {fwNormalizeWorktrees: () => ({})}, pmMergedPulseUntil: 0,
    pmLastMergedCount: null, PM_FLOW_ACTIVE_WINDOW_MS: 100});
  vm.runInContext(between("function buildPmStages(", "window.renderPmAnimatedFlowchart = function renderPmAnimatedFlowchart"), ctx);
  const state = (snap, id) => {
    const {count, status} = ctx.buildPmStages(snap).find(stage => stage.id === id);
    return [count, status];
  };
  for (const source of [undefined, {ok:false, items:[]}, {status:"unavailable", count:null, items:[]},
    {stale:true, items:[{number:1}]}]) {
    assert.deepEqual(state({open_prs:source}, "review"), [null, "UNKNOWN"]);
    assert.deepEqual(state({merged_prs:source}, "merged"), [null, "UNKNOWN"]);
  }
  assert.deepEqual(state({open_prs:{ok:true, items:[]}}, "review"), [0, "CLEAR"]);
  assert.deepEqual(state({open_prs:[{number:1}, {isDraft:true}]}, "review"), [1, "IN REVIEW"]);
  for (const snap of [{merged_count:0}, {merged_recent:[]}, {merged_prs:{count:0, items:[]}}]) {
    assert.deepEqual(state(snap, "merged"), [0, "NONE"]);
  }
  assert.deepEqual(state({merged_prs:{count:3, items:[]}}, "merged"), [3, "SHIPPED"]);
});
