"use strict";

const assert = require("node:assert/strict");
const test = require("node:test");
const { JSDOM } = require("node:module").createRequire(require.resolve("../desktop/package.json"))("jsdom");
const { bundle } = require("./support/web_page.cjs");
const dashboard = bundle("dashboard.js");

function section(start, end) {
  const i = dashboard.indexOf(start), j = dashboard.indexOf(end, i);
  assert.ok(i >= 0 && j > i, start);
  return dashboard.slice(i, j);
}

function charts(t, pmFirst = false) {
  const dom = new JSDOM("<main></main><aside></aside><button>Outside</button>", { runScripts: "outside-only" });
  const win = dom.window;
  t.after(() => win.close());
  const mount = win.document.querySelector("main"), other = win.document.querySelector("aside");
  Object.assign(win, {
    matchMedia: () => ({ matches: false }), fwStopInterval() {}, fwVisibleInterval() {},
    dom: { flowchartMount: mount }
  });
  win.eval(section("  function fwNormalizeWorktrees(", "  function worktreeCountLabel(") +
    section("    const FLOWCHART_IS_DEMO =", "    function setFlowchartVisible("));
  const overview = bundle("overview-panels.js"), pm = bundle("viz-guide-and-pm-flow.js");
  win.eval(pmFirst ? pm : overview);
  const initial = pmFirst ? win.renderPmAnimatedFlowchart : win.renderOrbisFlowchart;
  win.eval(pmFirst ? overview : pm);
  assert.equal(typeof initial, "function");
  assert.equal(pmFirst ? win.renderPmAnimatedFlowchart : win.renderOrbisFlowchart, initial);
  assert.notEqual(win.renderOrbisFlowchart, win.renderPmAnimatedFlowchart);
  return { win, mount, other, doc: win.document };
}

const snap = { worktrees: [], open_prs: [], merged_count: 1 };
for (const pmFirst of [false, true]) {
  test("the PM tab chooses its renderer explicitly with " + (pmFirst ? "PM" : "overview") + " loaded first", t => {
    const { win, mount, other } = charts(t, pmFirst);
    win.renderFlowchartView(snap);
    assert.equal(mount.querySelectorAll(".fw-pmf-node").length, 5);
    win.renderOrbisFlowchart(other, snap, true);
    assert.equal(other.querySelector(".orbis-flow__demo").hidden, false);
    win.renderPmAnimatedFlowchart = undefined;
    win.renderFlowchartView(snap);
    assert.ok(mount.querySelector(".orbis-flow__grid"));
  });
}

test("PM stages retain identity on a clock tick and focus, selection and data on a change", t => {
  const { win, mount, doc } = charts(t);
  const review = () => mount.querySelector('[data-stage-id="review"]');
  win.renderFlowchartView(snap);
  const before = review();
  before.focus();
  before.dispatchEvent(new win.KeyboardEvent("keydown", { key: "Enter" }));
  win.renderFlowchartView({ ...snap, generated_at: "later" });
  assert.equal(doc.activeElement, before);
  assert.equal(review(), before);
  win.renderFlowchartView({ ...snap, open_prs: [{ number: 3, title: "Active review" }] });
  assert.equal(doc.activeElement, review());
  assert.ok(review().classList.contains("is-selected"));
  assert.match(review().getAttribute("aria-label"), /1 items/);
  assert.match(mount.querySelector(".fw-pmf-inspector").textContent, /Active review/);
});

test("PM zoom, activity changes and focus stay scoped to the owning mount", t => {
  const { win, mount, other, doc } = charts(t);
  const zoomIn = () => mount.querySelector('[title="Zoom in"]');
  win.renderFlowchartView(snap);
  const before = zoomIn();
  before.focus();
  before.click();
  win.renderFlowchartView({ ...snap });
  assert.equal(doc.activeElement, before);
  win.__fwOrchPromptActive = true;
  win.renderFlowchartView(snap);
  assert.equal(doc.activeElement, zoomIn());
  assert.equal(mount.querySelector('[title="Fit 100%"]').textContent, "110%");
  assert.match(mount.querySelector('[data-stage-id="progress"]').getAttribute("aria-label"), /RUNNING/);
  win.renderPmAnimatedFlowchart(other, snap);
  assert.equal(doc.activeElement, zoomIn());
  const outside = doc.querySelector("body > button");
  outside.focus();
  win.renderFlowchartView({ ...snap, merged_count: 2 });
  assert.equal(doc.activeElement, outside);
});

test("the overview stops transient shipping activity when the next snapshot has the same rows", t => {
  const { win, mount } = charts(t);
  const head = "a".repeat(40);
  const merged_prs = [{ number: 9, headRefOid: head, title: "Shipped" }];
  win.renderOrbisFlowchart(mount, { generated_at: 1, gate_queue: { running: [{ pr: 9, head }] } });
  win.renderOrbisFlowchart(mount, { generated_at: 2, merged_prs });
  const shipping = () => mount.querySelectorAll('[data-link="spine"]')[3].dataset.activeFlow;
  assert.equal(shipping(), "1");
  win.renderOrbisFlowchart(mount, { generated_at: 3, merged_prs });
  assert.equal(shipping(), "0");
});

test("overview updates preserve the focused card, stage expander and open detail link", t => {
  const { win, mount, other, doc } = charts(t);
  const queued = Array.from({ length: 22 }, (_, id) => ({ id, title: "Work " + id, url: "https://example.org/" + id }));
  const draw = (at, rows = queued) => win.renderOrbisFlowchart(mount, { generated_at: at, backlog: { queued: rows } });
  const more = () => mount.querySelector(".orbis-flow__more");
  const first = () => mount.querySelector(".orbis-flow__card");
  draw(1);
  const original = first();
  original.focus();
  draw(2, structuredClone(queued));
  assert.equal(doc.activeElement, original);
  win.renderOrbisFlowchart(other, { backlog: { queued } });
  assert.equal(doc.activeElement, original);
  draw(3, [{ ...queued[0], title: "Renamed" }, ...queued.slice(1)]);
  assert.equal(doc.activeElement, first());
  assert.match(first().textContent, /Renamed/);
  more().click();
  assert.equal(more().getAttribute("aria-expanded"), "true");
  draw(4, queued.slice(0, 21));
  assert.equal(doc.activeElement, more());
  assert.equal(more().getAttribute("aria-expanded"), "true");
  const dialog = mount.querySelector("dialog");
  dialog.showModal = () => { dialog.open = true; };
  first().click();
  dialog.querySelector("a").focus();
  draw(5);
  assert.equal(doc.activeElement, dialog.querySelector("a"));
  draw(6, [{ ...queued[0], url: null }, ...queued.slice(1)]);
  assert.equal(doc.activeElement, dialog.querySelector("button"));
});
