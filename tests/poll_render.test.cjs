const test = require("node:test");
const assert = require("node:assert/strict");
const { fixture, section, response } = require("./support/web_telemetry.cjs");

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

test("live polls skip hydration and quota writes until nested readings change or recover", async t => {
  const { win, run } = fixture(t, '<button id="liveRefreshBtn"></button><main id="simpleQuotasMount"></main><output></output>');
  const data = { generated_at: "fixed", providers: { rows: [] }, active_prompts: [{ phase: "idle" }] };
  let offline = false;
  const output = win.document.querySelector("output");
  const noop = () => {};
  const no = () => false;
  Object.assign(win, {
    $: id => win.document.getElementById(id), state: { mode: "default", maximizeUsage: {} },
    fwDemoActive: no, fwSyntheticSnapshot: no, shouldSkipBackgroundHydrate: no, isPollResponseStale: no,
    async fwPanelRead() { if (offline) throw Error("offline"); return { data: structuredClone(data) }; },
    hydrateDelegatePreference: noop, ossSwitch: { hydrate: noop }, renderFallbackModels: noop,
    openPrView: () => ({ recent: [] }), capturePollUiState: noop, restorePollUiState: noop,
    buildLiveProviders: d => d.providers.rows, applySavedProviderCustomization: rows => rows,
    buildLiveInbox: () => [], buildLiveMachines: () => [], populateComposerComputers: noop,
    guardModules: () => [], computeMaxUsageProjection: () => ({}), updateLivePrioritizationItems: noop,
    renderOverviewStatus: noop, renderLiveOverviewStream: noop, swimlaneZoom: 1, swimlaneGroupMode: "",
    renderLiveSwimlanes: noop, renderPrioritizationPanel: noop, renderMaximizeUsage: noop, renderPipeline: noop,
    renderHooksControl: noop, renderSafety: noop, renderFleet: noop, renderInbox: noop, renderCustomizeModal: noop, renderCompanionWidget: noop,
    syncPromptConsoleWithLive(d) { output.textContent = d.active_prompts[0].phase; },
    orbitEngine: null, updateLiveHeaderStatus: noop, renderGuardSettings() { output.textContent = "error"; },
    renderOverviewProviders: noop, fmtClockShort: String, fmtPctOrUnknown: n => n + "%", escapeHtml: String,
    syncTimelineQuotaSummary: noop, saveLiveSnapshotCache: noop, fwSliceFingerprint: JSON.stringify, liveRenderFp: {},
  });
  run(section("  const LIVE_POLL_VISIBLE_MS =", "  let swimlaneZoom =") +
    section("  function renderQuotas(force)", "  function renderPipeline()") +
    section("  function hydrateFromLive(", "  function buildAuxFetchInit"));
  const poll = () => win.fetchLive(false);
  await poll();
  assert.equal(output.textContent, "idle");
  const writes = observe(win);
  await poll();
  await poll();
  assert.equal(writes(), 0);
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
