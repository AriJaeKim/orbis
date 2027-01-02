const test = require("node:test");
const assert = require("node:assert/strict");
const { readFileSync } = require("node:fs");
const { join } = require("node:path");
const { JSDOM } = require("../desktop/node_modules/jsdom");
const read = name => readFileSync(join(__dirname, "../web", name), "utf8");
const html = require("./support/web_page.cjs").rawPage();
const dashboard = name => read("assets/bundles/dashboard/" + name + ".js");
const navigation = dashboard("16-render-companion-widget");
const buttons = dashboard("47-handle-overview-block-toggle-click");
function shell(saved) {
  const dom = new JSDOM(html, { runScripts: "outside-only", url: "https://orbis.test" });
  const w = dom.window;
  const $ = id => w.document.getElementById(id);
  Object.assign(w, {
    $, state: {}, minimizedMap: {}, liveData: null, orbitEngine: null, prefsHydrating: true,
    readLivePrefs: () => saved, saveLivePrefs() {}, liveFetchErr: null, liveUsingCachedSnapshot: false,
    fwDemoActive: () => false, fwAfterPaint: fn => fn(), requestAnimationFrame: fn => fn(),
    closeSettings: () => $("settingsBackdrop").classList.remove("is-open"),
    FW_PROJECTS_API: { list: () => [{ id: "one", name: "<One>", pinnedOverview: true },
      { id: "two", name: "Two" }], open: id => { w.selected = id; } },
  });
  w.eval(navigation.slice(navigation.indexOf("window.switchTab =")));
  w.eval(buttons.slice(buttons.indexOf("    wireDestinations();"), buttons.indexOf('    $("maxuMasterToggle")')));
  w.switchTab("overview");
  w.prefsHydrating = false;
  return { w, $, dom };
}
test("both navigation bars start on Now, with Settings available in System", t => {
  const { w, $, dom } = shell(null);
  t.after(() => dom.window.close());
  for (const bar of [".desktop-nav", ".bottom-nav"]) {
    assert.deepEqual([...w.document.querySelectorAll(bar + " [data-tab]")].map(b => b.textContent.trim()),
      ["Now", "Chat", "Work", "System"]);
  }
  assert.equal(w.state.tab, "home");
  assert.ok($("openSettingsBtn").closest("#tab-fleet"));
  assert.equal($("homeJobs").textContent, "Prompts Unknown · Gates Unknown");
  w.dispatchEvent(new w.CustomEvent("fw:live-connected", { detail: {
    gate_queue: { running: [{}] }, active_prompts: [], providers: { codex: { ok: true, weekly_pct: 0 } },
  }}));
  assert.equal($("homeJobs").textContent, "Prompts 0 · Gates 1");
  assert.equal($("homeUsage").textContent, "codex 0% weekly");
  assert.equal($("homeProjects").textContent, "<One>");
  assert.ok(!$("homeProjects").querySelector("one"));
});
test("Home summary accepts live prompt counts and legacy arrays, hiding disconnected values", t => {
  const { w, $, dom } = shell(null);
  t.after(() => dom.window.close());
  for (const [active_prompts, expected] of [[3, "3"], [0, "0"], [[{}, {}], "2"], [null, "Unknown"], [-1, "Unknown"]]) {
    w.renderHome({ active_prompts });
    assert.equal($("homeJobs").textContent, "Prompts " + expected + " \u00b7 Gates Unknown");
  }
  w.liveFetchErr = "offline";
  w.renderHome({ active_prompts: 3 });
  assert.match($("homeJobs").textContent, /^Prompts Unknown /);
});
test("restore uses the original Web keys, including overview, quotas and timeline", t => {
  const saved = { tab: "overview" };
  const { w, dom } = shell(saved);
  t.after(() => dom.window.close());
  assert.equal(w.state.tab, "overview");
  w.prefsHydrating = true;
  for (const [key, tab, active] of [
    ["overview", "overview", "chats"], ["quotas", "quotas", "work"], ["timeline", "quotas", "work"],
    ["constellation", "constellation", "fleet"], ["monitor", "monitor", "fleet"], ["fleet", "fleet", "fleet"],
    ["__proto__", "home", "home"],
  ]) {
    saved.tab = key;
    w.switchTab("overview");
    assert.equal(w.document.querySelector(".tab-panel.is-active").id, "tab-" + tab);
    assert.equal(w.document.querySelector(".desktop-nav .is-active").dataset.tab, active);
  }
});
test("both quota shortcuts leave Project or pipeline and reveal Usage limits in every mode", t => {
  const { w, $, dom } = shell({ tab: "timeline" });
  t.after(() => dom.window.close());
  for (const id of ["ovMaxTokenOpenTimelineBtn", "settingsOpenQuotasBtn"]) {
    w.switchMonitorSub("pipeline");
    $("timelineQuotaDetails").open = false;
    $("settingsBackdrop").classList.add("is-open");
    $(id).click();
    assert.equal(w.state.tab, "monitor");
    assert.equal(w.state.monitorSub, "compute");
    assert.ok($("timelineQuotaDetails").open);
    assert.ok(!$("timelineQuotaDetails").closest(".pro-only"));
    assert.ok(!$("settingsBackdrop").classList.contains("is-open"));
  }
  assert.doesNotMatch(html, /~40%|~96%|maxu-mod-gain|Preview Selector|class="tag ok mono"[^>]*>Loading/);
});
test("Work uses the existing project detail editor and all-projects action", t => {
  const { w, $, dom } = shell({ tab: "quotas" });
  t.after(() => dom.window.close());
  for (const section of ["schedules", "loops", "pipeline"]) {
    w.document.querySelector('[data-work-section="' + section + '"]').click();
    const panel = $("fleet-" + section);
    assert.ok(panel.closest(".tab-panel.is-active"));
    assert.ok(panel.classList.contains("is-active"));
    assert.ok(panel.closest(".work-expanded"));
    w.switchTab("work");
    assert.ok(!panel.closest(".work-expanded"));
  }
  const picker = $("workProjectScope");
  assert.equal(picker.options.length, 3);
  picker.value = "two";
  picker.dispatchEvent(new w.Event("change"));
  assert.equal(w.selected, "two");
  $("fwProjBackBtn").onclick = () => { w.selected = null; };
  picker.value = "";
  picker.dispatchEvent(new w.Event("change"));
  assert.equal(w.selected, null);
  for (const id of ["fwProjDetGoalInput", "fwProjectMemory", "fwProjDetailSectionPills", "fwProjPrompterTarget",
    "parallelLanesList", "fwApprovalInbox"]) assert.ok($(id).closest("#tab-quotas"), id);
});

test("Now and System shortcuts reach the canonical Work, Safety, Usage, Orbit and Engine controls", t => {
  const { w, $, dom } = shell(null);
  t.after(() => dom.window.close());
  const click = selector => w.document.querySelector(selector).click();
  click("#tab-home [data-system-route=work]");
  assert.equal(w.state.tab, "quotas");
  for (const [route, tab] of [["usage", "monitor"], ["constellation", "constellation"], ["safety", "fleet"]]) {
    w.switchTab("system");
    click("#tab-fleet [data-system-route=" + route + "]");
    assert.equal(w.state.tab, tab);
    assert.ok(w.document.querySelector(".desktop-nav [data-tab=fleet]").classList.contains("is-active"));
  }
  assert.equal($("fwSafetyTeamGateDetails").open, true);
  const events = [];
  w.fwOpenSettings = page => events.push(page);
  w.fwSettingsSections = { reveal: card => events.push(card.id) };
  click("#tab-fleet [data-system-settings=engine]");
  click("#tab-fleet [data-system-settings=about]");
  assert.deepEqual(events, ["engine", "fwEngineRagEngineGroup", "about"]);
});
test("explicit Work routes reveal only the requested panel before focus and scroll", t => {
  const { w, $, dom } = shell(null);
  t.after(() => dom.window.close());
  const min = dashboard("50-load-minimized-state");
  w.eval(min.slice(min.indexOf("  function saveMinimizedState"), min.indexOf("  function markOrbitGuideSeen")));
  Object.assign(w, { minimizedMap: { unrelated: true }, saveCustomization() {}, renderCustomizeModal() {} });
  w.state.overviewBlocks = { unrelated: false };
  for (const id of ["workOpenPrsList", "workCoreQueueList", "backlogPanel"]) {
    const list = $(id), box = list.closest("[data-overview-block]");
    const { overviewBlock: key, minId } = box.dataset;
    const details = w.document.createElement("details");
    list.before(details);
    details.append(list);
    let scrolls = 0;
    list.scrollIntoView = () => {
      assert.equal(w.document.activeElement, list);
      assert.ok(details.open);
      assert.ok(!box.matches(".overview-block-hidden,.panel-minimized,.is-minimized"));
      scrolls++;
    };
    for (const direct of (id === "backlogPanel" ? [false] : [false, true])) {
      details.open = false;
      box.classList.add("overview-block-hidden", "panel-minimized");
      w.state.overviewBlocks[key] = false;
      w.minimizedMap[minId] = true;
      w.applyMinimizedState();
      if (id === "backlogPanel") assert.equal(w.navigateHomeTarget("backlog"), true);
      else if (direct) w.switchTab(key);
      else w.document.querySelector('[aria-controls="' + id + '"]').click();
      assert.equal(w.state.tab, "quotas");
      assert.equal(w.state.overviewBlocks[key], true);
      assert.equal(box.querySelector(".fw-min-btn").getAttribute("aria-expanded"), "true");
      assert.deepEqual(w.minimizedMap, { unrelated: true });
      assert.equal(w.state.overviewBlocks.unrelated, false);
    }
    assert.equal(scrolls, id === "backlogPanel" ? 1 : 2);
  }
});
test("Hide help tips leaves the About guide available", t => {
  const { w, $, dom } = shell(null);
  t.after(() => dom.window.close());
  w.document.body.classList.add("fw-hide-help-tips");
  const guide = $("openGlossaryBtn");
  assert.ok(guide.closest("#settingsPageAbout"));
  for (const file of ["assets/styles/unified-design-system-b.css", "assets/bundles/dashboard/21.css"]) {
    const selector = read(file).match(/[^\n{,]*fw-hide-help-tips[^\n{,]*#openGlossaryBtn/)[0];
    assert.equal(guide.matches(selector), false);
  }
});
