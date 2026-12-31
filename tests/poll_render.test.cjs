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

test("timestamp-only live polls keep current data without DOM writes and recover after errors", async t => {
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
  offline = true;
  await poll();
  assert.equal(output.textContent, "error");
  offline = false;
  await poll();
  assert.equal(output.textContent, "done");
});
