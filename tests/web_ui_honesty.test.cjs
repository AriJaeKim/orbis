"use strict";
const test = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const ROOT = path.join(__dirname, "..");
const read = (p) => fs.readFileSync(path.join(ROOT, p), "utf8").replace(/\r\n/g, "\n");

test("BL-0091: the concurrency chart subtitle counts only measured samples", () => {
  const window = {};
  const document = { readyState: "loading", addEventListener() {}, getElementById: () => null };
  // Expose the module's sample buffer so missing and measured points can be seeded directly.
  const source = read("web/assets/fleet_visualizer.js")
    .replace("window.fwUxW3 = {", "window.__state = state; window.fwUxW3 = {");
  const context = vm.createContext({ window, document, localStorage: { getItem: () => null, setItem() {} }, setTimeout() {}, console });
  vm.runInContext(read("web/assets/fleet_graph.js"), context);
  vm.runInContext(source, context);
  const subtitle = (samples) => {
    window.__state.samples = samples.map((concurrency) => ({ concurrency }));
    const box = { innerHTML: "" };
    window.fwUxW3.renderChartsInto(box);
    const metric = box.innerHTML.match(/Active agents \+ running gates · ([^<]*)/);
    return metric && metric[1];
  };
  assert.equal(subtitle([null, 2, undefined, 0, null]), "2 live samples");
  assert.equal(subtitle([null, 3]), "1 live sample");
  assert.equal(subtitle([null, null]), "0 live samples");
});

test("BL-0093: CORE Gate elapsed time rounds total seconds before splitting", () => {
  const html = require("./support/web_page.cjs").dashboardPage().replace(/\r\n/g, "\n");
  const start = html.indexOf("function pcRenderSubagents(data) {");
  const end = html.indexOf("\n  }\n", start) + "\n  }\n".length;
  assert.ok(start >= 0 && end > start);
  const cards = [];
  const context = vm.createContext({
    $: () => ({ appendChild() {} }),
    promptConsoleState: { phase: "READY", lastSel: {}, lastDelSum: { meta: {} } },
    state: {},
    liveData: {},
    pcCreateAgentCard: (title, meta) => { cards.push({ title, meta }); return {}; },
    guardSummary: () => "",
    fwNormalizeWorktrees: () => ({ items: [] }),
    worktreeCountLabel: () => "0",
  });
  vm.runInContext(html.slice(start, end), context);
  const elapsed = (elapsed_s) => {
    cards.length = 0;
    context.pcRenderSubagents({ gate_queue: { running: [{ pr: 7, elapsed_s }] } });
    return cards.find((c) => c.title === "CORE Gate #7").meta.split(" · ").pop();
  };
  assert.equal(elapsed(59.6), "1m 0s");
  assert.equal(elapsed(119.5), "2m 0s");
  assert.equal(elapsed(59.4), "0m 59s");
  for (const unmeasured of [undefined, NaN, Infinity, -5]) assert.equal(elapsed(unmeasured), "active");
  assert.equal(elapsed(0), "0m 0s");
});
