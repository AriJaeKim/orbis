const test = require("node:test");
const assert = require("node:assert/strict");
const { fixture, section, response } = require("./support/web_telemetry.cjs");

test("fwBusy recognizes prompt counts and legacy arrays", t => {
  const { win, run } = fixture(t, "<main></main>");
  run(section("  const INTERACTION_ACTIVE_MS =", "  function noteInput()") + "globalThis.fwBusy = fwBusy;");
  for (const [active_prompts, expected] of [
    [1, true], [0, false], [["p1"], true], [null, false],
    [[], false], [-1, false], [1.5, false], ["1", false],
  ]) {
    win.__fwLiveSnapshot = { active_prompts };
    assert.equal(win.fwBusy(), expected, JSON.stringify(active_prompts));
  }
});

function observe(win) {
  const records = [];
  const observer = new win.MutationObserver(batch => records.push(...batch));
  observer.observe(win.document.body, { childList: true, attributes: true, characterData: true, subtree: true });
  return () => records.splice(0).length + observer.takeRecords().length;
}

test("status polls keep heartbeats but skip unchanged pipeline and badge writes", async t => {
  const { win, run } = fixture(t, "<span></span><main></main>");
  let data = { connected: true, context_pct: 30, status: { phase: "idle" } };
  let beats = 0;
  Object.assign(win, {
    demo: false, isOrchVisible: () => true, fwTimedRequest: (_, fn) => fn(),
    fetch: async () => response(structuredClone(data), data ? 200 : 503),
    __fwMarkLiveHeartbeat() { beats++; },
    __fwRefreshOrchPipeline() { win.document.querySelector("main").textContent = data.status.phase; },
  });
  run('const status = document.querySelector("span");' +
    section("    function setStatus(label, tone, model", "    fwOnReconnect(() => refreshOrchLiveStatus"));
  const poll = win.refreshOrchLiveStatus;
  await poll();
  const writes = observe(win);
  await poll();
  await poll();
  assert.equal(beats, 3);
  assert.equal(writes(), 0);
  data.status.phase = "running";
  await poll();
  assert.match(win.document.body.textContent, /running/);
  const good = data;
  data = null;
  await poll();
  assert.match(win.document.body.textContent, /Offline/);
  data = good;
  await poll();
  assert.match(win.document.body.textContent, /Connected.*30%/);
});

function liveFixture(t) {
  const { win, run } = fixture(t, `
    <button id="fleetDelegatePreference"></button><button id="ossReuseCheck"></button>
    <span id="simpleStatusBadge"></span><span id="liveRefreshAge"></span>
    <main id="simpleQuotasMount"></main><output></output>`);
  const data = { generated_at: "2026-01-01T00:00:00Z", toggles: { oss_reuse_check: true }, providers: { rows: [] }, active_prompts: [{ phase: "idle" }] };
  let offline = false;
  const output = win.document.querySelector("output");
  const noop = () => {};
  const no = () => false;
  Object.assign(win, {
    $: id => win.document.getElementById(id), state: { mode: "default", maximizeUsage: {} },
    fwDemoActive: no, fwSyntheticSnapshot: no, shouldSkipBackgroundHydrate: no, isPollResponseStale: no,
    async fwPanelRead() { if (offline) throw Error("offline"); return { data: structuredClone(data) }; },
    updateProGuideCountdown: noop, updateTailscaleReconnectPill: noop, renderFallbackModels: noop,
    openPrView: () => ({ recent: [], conflicts: [] }), capturePollUiState: noop, restorePollUiState: noop,
    buildLiveProviders: d => d.providers.rows, applySavedProviderCustomization: rows => rows,
    buildLiveInbox: () => [], buildLiveMachines: () => [], populateComposerComputers: noop,
    guardModules: () => [], computeMaxUsageProjection: () => ({}), updateLivePrioritizationItems: noop,
    renderProGuidance: noop, applyOverviewBlockVisibility: noop, renderLiveOverviewStream: noop, swimlaneZoom: 1, swimlaneGroupMode: "",
    renderLiveSwimlanes: noop, renderPrioritizationPanel: noop, renderMaximizeUsage: noop, renderPipeline: noop,
    renderHooksControl: noop, renderSafety: noop, renderFleet: noop, renderInbox: noop, renderCustomizeModal: noop, renderCompanionWidget: noop,
    syncPromptConsoleWithLive(d) { output.textContent = d.active_prompts[0].phase; },
    orbitEngine: null, renderGuardSettings() { output.textContent = "error"; },
    renderOverviewProviders: noop, fmtClockShort: String, fmtPctOrUnknown: n => n + "%", escapeHtml: String,
    syncTimelineQuotaSummary: noop, saveLiveSnapshotCache: noop, fwSliceFingerprint: JSON.stringify, liveRenderFp: {},
  });
  run(section("  const LIVE_POLL_VISIBLE_MS =", "  let swimlaneZoom =") +
    section("  const delegatePreference =", "  async function hydrateLiveMaximizeUsage()") +
    section("  function renderOverviewStatus(force)", "  function renderPipeline()") +
    section("  function updateLiveHeaderStatus()", "  function buildAuxFetchInit"));
  const poll = () => win.fetchLive(false);
  return { win, run, poll, data, output, setOffline(value) { offline = value; } };
}

test("timestamp-only live polls keep current data without DOM writes and recover after errors", async t => {
  const { win, run, poll, data, output, setOffline } = liveFixture(t);
  await poll();
  assert.equal(output.textContent, "idle");
  assert.equal(win.$("simpleStatusBadge").textContent, "Check Meter");
  assert.equal(win.$("ossReuseCheck").getAttribute("aria-checked"), "true");
  assert.equal(win.$("liveRefreshAge").textContent, "0s");
  const writes = observe(win);
  data.generated_at = "2026-01-01T00:00:05Z";
  await poll();
  assert.equal(writes(), 0);
  assert.equal(run("liveData.generated_at"), data.generated_at);
  assert.equal(win.liveData, win.__fwLiveSnapshot);
  assert.equal(win.liveData.generated_at, data.generated_at);
  data.snapshot_age_s = 5;
  await poll();
  assert.equal(writes(), 0);
  // The server applied the PATCH, but the first confirming poll arrived mid-save.
  const patch = Promise.withResolvers();
  const rolledBack = Promise.withResolvers();
  win.fetch = () => patch.promise;
  win.showToast = () => rolledBack.resolve();
  const toggle = win.$("ossReuseCheck");
  toggle.click();
  data.toggles.oss_reuse_check = false;
  await poll();
  assert.equal(toggle.disabled, true);
  patch.reject(new Error("timeout"));
  await rolledBack.promise;
  assert.equal(toggle.getAttribute("aria-checked"), "true");
  await poll();
  assert.equal(toggle.getAttribute("aria-checked"), "false");

  data.providers.rows.push({ id: "local", win5h: 12 });
  await poll();
  assert.match(win.document.body.textContent, /12%/);
  data.providers.rows[0].win5h = 23;
  data.active_prompts[0].phase = "working";
  await poll();
  assert.match(win.document.body.textContent, /23%/);
  assert.equal(output.textContent, "working");
  data.active_prompts[0].phase = "done";
  await poll();
  assert.equal(output.textContent, "done");
  setOffline(true);
  await poll();
  assert.equal(output.textContent, "error");
  setOffline(false);
  await poll();
  assert.equal(output.textContent, "done");
});

function conditionalPoll(t) {
  const { win, run, data, poll } = liveFixture(t);
  const tag = 'W/"live"';
  let now = Date.parse(data.generated_at);
  win.Date.now = () => now;
  data.fleet = { nodes: [{ host: "first", is_self: true }] };
  data.open_prs = { ok: true, items: [{ number: 1, updated_at: data.generated_at }] };
  const calls = { reads: [], writes: 0, encodes: 0, lists: 0, retries: 0, secrets: 0, errors: 0 };
  Object.assign(win, {
    fwLivePath: "/v1/live", fwOssOnboarding: { generation: 1 }, __fwLivePollEpoch: 0,
    __fwFlushOfflinePrompts() { calls.retries++; },
    __fwPollPendingSecrets() { calls.secrets++; },
    showToast() {}, invalidateLiveRenderFingerprints() { win.liveRenderFp = {}; },
    renderPipeline() { calls.lists++; win.document.querySelector("main").replaceChildren("list"); },
    async fetch(url, init) {
      const known = init.headers?.["If-None-Match"];
      calls.reads.push([url, known]);
      return { status: known ? 304 : 200, ok: !known, headers: { get: () => tag },
        json: () => { if (known) throw Error("304 body read"); return structuredClone(data); } };
    },
  });
  win.console.error = () => { calls.errors++; };
  const stringify = win.JSON.stringify;
  win.JSON.stringify = (...args) => { calls.encodes++; return stringify(...args); };
  const storage = win.Storage.prototype.setItem;
  win.Storage.prototype.setItem = function (...args) { calls.writes++; return storage.apply(this, args); };
  run(section("async function fwTimedRequest(", "// A single in-flight read per mutation epoch.") +
    section("  const STALE_PR_WINDOW_MS =", "  function buildCompanionLocalReply(") +
    section("  function loadLiveSnapshotCache()", "  function updateTailscaleReconnectPill()"));
  return { win, poll, calls, data, tag, advance(ms) { now += ms; } };
}

test("one live 200 then 100 validated weak 304s keep freshness and retries without encoding, writing or replacing lists", async t => {
  const { win, poll, calls, advance, tag } = conditionalPoll(t);
  await poll();
  assert.equal(calls.lists, 1);
  assert.equal(calls.writes, 1);
  const baseline = calls.encodes;
  assert.ok(baseline >= 2);
  const list = win.document.querySelector("main").firstChild;
  for (let i = 0; i < 100; i++) {
    advance(5000);
    win.updateLiveHeaderStatus();
    assert.equal(win.$("liveRefreshAge").textContent, "5s");
    await poll();
    assert.equal(win.$("liveRefreshAge").textContent, "0s");
  }
  assert.equal(calls.reads.length, 101);
  assert.ok(calls.reads.slice(1).every(([url, value]) => url === "/v1/live" && value === tag));
  assert.equal(calls.encodes, baseline);
  assert.equal(calls.writes, 1);
  assert.equal(calls.lists, 1);
  assert.equal(win.document.querySelector("main").firstChild, list);
  assert.equal(calls.retries, 100);
  assert.equal(calls.secrets, 101);
  assert.equal(calls.errors, 0);
  advance(24 * 60 * 60 * 1000);
  await poll();
  assert.equal(calls.lists, 2, "PR crossed the recent window");
  assert.equal(calls.writes, 1);
});

test("retained live data needs a successful paint for this UI generation and foreground state", async t => {
  const { win, calls, poll } = conditionalPoll(t);
  await poll();
  for (const change of [
    () => win.__fwLivePollEpoch++, () => win.state.mode = "pro",
    () => win.liveRenderFp.snapshot = "", () => win.__fwLiveSnapshot = {},
  ]) {
    const before = calls.encodes;
    change();
    await poll();
    assert.ok(calls.encodes > before);
  }
  let renders = 0;
  const render = win.syncPromptConsoleWithLive;
  win.syncPromptConsoleWithLive = data => { renders++; render(data); };
  win.shouldSkipBackgroundHydrate = () => true;
  await poll();
  await poll();
  assert.equal(renders, 0);
  win.shouldSkipBackgroundHydrate = () => false;
  await poll();
  await poll();
  assert.equal(renders, 1);
  win.liveRenderFp.snapshot = "";
  win.syncPromptConsoleWithLive = () => { throw Error("paint failed"); };
  await poll();
  assert.equal(calls.errors, 1);
  win.syncPromptConsoleWithLive = () => renders++;
  await poll();
  await poll();
  assert.equal(renders, 2);
  win.isPollResponseStale = () => true;
  await poll();
  win.isPollResponseStale = () => false;
  const before = calls.encodes;
  await poll();
  assert.ok(calls.encodes > before);
  assert.equal(calls.writes, 1);
});

test("live validators do not cross host identity, onboarding, mutation, force refresh or tag mismatch", async t => {
  const { win, calls, poll, tag } = conditionalPoll(t);
  await poll();
  for (const invalidate of [
    () => win.liveData.fleet.nodes[0].host = "second",
    () => win.fwOssOnboarding.generation++,
    () => win.fwPanelReadsInvalidate(win.fwLivePath),
  ]) {
    invalidate();
    await poll();
    assert.equal(calls.reads.at(-1)[1], undefined);
  }
  await win.fetchLive(true);
  assert.deepEqual(calls.reads.at(-1), ["/v1/live?refresh=1", undefined]);
  await poll();
  assert.equal(calls.reads.at(-1)[1], undefined);
  const fetch = win.fetch;
  win.fetch = async () => ({ status: 304, headers: { get: () => tag + "different" } });
  await assert.rejects(win.fwPanelRead(win.fwLivePath), /Unvalidated/);
  win.fetch = fetch;
  await poll();
  assert.equal(calls.reads.at(-1)[1], undefined);
  assert.equal(calls.errors, 0);
});


test("a new origin cannot join an old host's in-flight live read or inherit its tag", async () => {
  const vm = require("node:vm");
  const replies = [], requests = [];
  const ctx = vm.createContext({
    location: { origin: "https://one.test" }, fwLivePath: "/v1/live", AbortController, setTimeout, clearTimeout,
    fetch(url, init) {
      requests.push(init.headers?.["If-None-Match"]);
      const reply = Promise.withResolvers();
      replies.push(reply);
      return reply.promise;
    },
  });
  vm.runInContext(section("async function fwTimedRequest(", "// A single in-flight read per mutation epoch."), ctx);
  const live = () => ctx.fwPanelRead(ctx.fwLivePath);
  const ok = host => ({ ok: true, status: 200, headers: { get: () => '"same"' }, json: async () => ({ host_id: host }) });
  const first = live();
  replies[0].resolve(ok("one"));
  await first;
  const old = live();
  ctx.location.origin = "https://two.test";
  const current = live();
  assert.deepEqual(requests, [undefined, '"same"', undefined]);
  replies[2].resolve(ok("two"));
  assert.equal((await current).data.host_id, "two");
  const revalidated = () => ({ status: 304, headers: { get: () => '"same"' } });
  replies[1].resolve(revalidated());
  await assert.rejects(old, /Unvalidated/);
  const next = live();
  replies[3].resolve(revalidated());
  assert.equal((await next).data.host_id, "two");
});

test("Team Gate writes only Safety with a timeline fallback and no required host", async t => {
  const { win, poll, data } = liveFixture(t);
  win.document.body.insertAdjacentHTML("beforeend",
    '<div id="timelineTeamGatePanel"><div id="timelineTeamGateBody"></div></div><div id="safetyTeamGateBody"></div>');
  win.renderTeamGatePoolsMarkup = gate => gate.label;
  data.team_gate = { label: "current" };
  await poll();
  assert.equal(win.$("safetyTeamGateBody").textContent, "current");
  assert.equal(win.$("timelineTeamGateBody").textContent, "");
  win.$("safetyTeamGateBody").remove();
  data.team_gate.label = "fallback";
  await poll();
  assert.equal(win.$("timelineTeamGateBody").textContent, "fallback");
  assert.equal(win.$("timelineTeamGatePanel").hidden, false);
  win.$("timelineTeamGatePanel").remove();
  data.team_gate.label = "unmounted";
  await poll();
  assert.ok(win.liveRenderFp.snapshot);
});
