"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { fixture, section } = require("./support/web_telemetry.cjs");
const asset = path => readFileSync("web/assets/" + path, "utf8");
function panel(t, html) {
  const { win, run } = fixture(t, html);
  const $ = id => win.document.getElementById(id);
  Object.assign(win, { $, escapeHtml: String, safeHttpUrl: String, fmtDurShort: String, state: { mode: "default", loops: [] },
    isProLikeMode: mode => mode === "pro", requestAnimationFrame: fn => fn() });
  return { win, run, $ };
}

test("Customize follows the Settings section after relocation and tolerates removal of the sheet", t => {
  const { win, run, $ } = panel(t, `
    <div id="settingsBackdrop">
      <div data-settings-page-panel="general"><details><div id="settingsOverviewBlocksList"></div></details></div>
      <div data-settings-page-panel="providers"><div id="settingsOverviewProvidersList"></div></div>
    </div><button id="customizeFwBtn"></button><button id="overviewCustomizeProvidersBtn"></button>`);
  const calls = [];
  win.fwOpenSettings = page => calls.push(page);
  run(section("  function openCustomizeFw(", "  function resetCustomizationToDefaults(") +
    section("    // Customize FW Modal", "    // Overview block visibility toggles"));
  $("customizeFwBtn").click();
  assert.ok($("settingsOverviewBlocksList").closest("details").open);
  $("overviewCustomizeProvidersBtn").click();
  $("settingsOverviewBlocksList").parentElement.parentElement.dataset.settingsPagePanel = "appearance";
  $("customizeFwBtn").click();
  $("settingsBackdrop").remove();
  $("customizeFwBtn").click();
  win.document.dispatchEvent(new win.KeyboardEvent("keydown", { key: "Escape" }));
  assert.deepEqual(calls, ["general", "providers", "appearance"]);
});

test("canonical Work lists and System controls take precedence and tolerate missing mounts", t => {
  const legacy = ["pipelineLoopsList", "fleetOpenPrsList", "overviewQueueList", "ragChunksList", "simpleFleetRunningMount",
    "overviewProvidersSlotSimple", "overviewProvidersSlotPro"];
  const { win, run, $ } = panel(t, [...legacy, "workCoreQueueList", "workOpenPrsList", "nowCoreQueueCount",
    "systemProvidersSlot", "systemMaxTokenSlot", "overviewProvidersSection", "overviewMaxTokenSection"]
    .map(id => '<div id="' + id + '"></div>').join(""));
  Object.assign(win, { fwNormalizeWorktrees: () => ({}), worktreeCountLabel: () => "?",
    fwNormalizeCollab: () => ({ items: [] }), liveData: {
      gate_queue: { running: [{ pr: 8 }], queued: [] },
      open_prs: { ok: true, items: [{ number: 8, title: "Review", url: "https://example.test/8" }] }
    } });
  win.state.loops = [{ state: "RUNNING", name: "PR #8", pct: "4m left" }];
  run(section("  const STALE_PR_WINDOW_MS =", "  function buildCompanionLocalReply(") +
    section("  function mountOverviewProviders()", "  function mountComposer()") +
    section("  function renderPipeline()", "  const SAFETY_TO_HOOK_KEY") +
    section("  function renderLiveOverviewStream(data)", "  function applySwimlaneZoom("));
  function render() {
    win.mountOverviewProviders();
    win.renderLiveOverviewStream(win.liveData);
    win.renderPipeline();
  }
  render();
  win.state.mode = "pro";
  render();
  assert.equal($("systemProvidersSlot").firstChild, $("overviewProvidersSection"));
  assert.equal($("systemMaxTokenSlot").firstChild, $("overviewMaxTokenSection"));
  assert.equal($("overviewMaxTokenSection").hidden, false);
  assert.match($("workCoreQueueList").textContent, /4m left/);
  assert.match($("nowCoreQueueCount").textContent, /1 running/);
  assert.equal($("workOpenPrsList").querySelector("a").href, "https://example.test/8");
  for (const id of legacy) assert.equal($(id).childElementCount, 0, id);
  $("workOpenPrsList").remove();
  $("workCoreQueueList").remove();
  render();
  assert.equal($("fleetOpenPrsList").querySelectorAll("a").length, 1);
  assert.match($("pipelineLoopsList").textContent, /PR #8/);
  win.document.body.replaceChildren();
  render();
});

test("RAG mounts once under System, defers hidden reads and tolerates a missing fleet panel", t => {
  const { win, run, $ } = panel(t, '<div id="systemRagContents"></div><div id="fleetRagContents"></div>');
  const mounted = [], loaded = [];
  Object.defineProperty(win.document, "hidden", { configurable: true, value: true });
  win.CFG = { contentsTtlMs: 10000 };
  win.mountFleetRagContents = host => { mounted.push(host); return { load: () => loaded.push(host) }; };
  run(section("  function bootFleet() {", '  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", bootFleet'));
  win.bootFleet();
  win.bootFleet();
  assert.deepEqual(mounted, [$("systemRagContents")]);
  assert.equal(loaded.length, 0);
  Object.defineProperty(win.document, "hidden", { value: false });
  win.document.dispatchEvent(new win.Event("visibilitychange"));
  assert.deepEqual(loaded, mounted);
  win.document.body.replaceChildren();
  win.bootFleet();
});

test("JSON opens the drawer pane or legacy dialog with no dependency on inspector bars", t => {
  for (const drawer of [true, false]) {
    const pre = '<pre id="fwJiPre"></pre>';
    const { win, run, $ } = panel(t, drawer ?
      '<div id="fwRightDrawer"><div data-rdrawer-pane="json">' + pre + '</div></div>' :
      '<dialog id="fwJsonInspectorDialog">' + pre + '</dialog>');
    const calls = [];
    Object.assign(win, { jiPre: $("fwJiPre"), dlg: $("fwJsonInspectorDialog"), SUBSYSTEMS: [{ key: "rag" }],
      __fwOpenRightDrawer: tab => calls.push(tab), loadSubsystemJson: key => calls.push(key) });
    run(section("  function openJsonInspector(subKey)", "  window.fwOpenJsonInspector ="));
    win.openJsonInspector("rag");
    assert.deepEqual(calls, drawer ? ["json", "rag"] : ["rag"]);
    if (!drawer) assert.equal(win.dlg.open, true);
    win.dlg = win.jiPre = null;
    win.openJsonInspector("rag");
  }
});

test("panel observers share one scoped observer and a hidden operator has no running interval", async t => {
  const { win, run, $ } = panel(t, '<details id="root"></details><div id="aux"></div>');
  let hidden = false, observers = 0, loads = 0, notifications = 0;
  const intervals = new Set();
  Object.defineProperty(win.document, "hidden", { get: () => hidden });
  win.MutationObserver = class extends win.MutationObserver { constructor(cb) { super(cb); observers++; } };
  win.setInterval = fn => { intervals.add(fn); return fn; };
  win.clearInterval = fn => intervals.delete(fn);
  run(asset("operator_panel.js"));
  const api = win.FWOperatorPanel;
  const notify = () => notifications++;
  const stop = api.observe($("aux"), { childList: true }, notify);
  api.observe($("root"), { attributeFilter: ["class"] }, notify);
  $("aux").append("a", "b");
  $("root").className = "active";
  await Promise.resolve();
  assert.equal(observers, 1);
  assert.equal(notifications, 1);
  stop();
  $("aux").append("c");
  $("root").title = "ignored";
  await Promise.resolve();
  assert.equal(notifications, 1);
  $("root").getClientRects = () => [{}];
  api.mount("root", () => () => { loads++; });
  api.mount("root", () => assert.fail("duplicate mount"));
  $("root").open = true;
  await new Promise(resolve => win.setTimeout(resolve, 5));
  assert.equal(loads, 1);
  assert.equal(intervals.size, 1);
  hidden = true;
  win.document.dispatchEvent(new win.Event("visibilitychange"));
  assert.equal(intervals.size, 0);
  hidden = false;
  win.document.dispatchEvent(new win.Event("visibilitychange"));
  await Promise.resolve();
  assert.equal(loads, 2);
  assert.equal(intervals.size, 1);
});
