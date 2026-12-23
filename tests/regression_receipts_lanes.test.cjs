"use strict";
const { test } = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const path = require("node:path");
const vm = require("node:vm");

const HTML = fs.readFileSync(path.join(__dirname, "../web/index.html"), "utf8");

function render(summary) {
  const start = HTML.indexOf("  function renderLiveRegressionSummary(");
  const end = HTML.indexOf("  async function fetchLiveRegressionSummary(", start);
  assert.ok(start > 0 && end > start, "regression renderer not found");
  const element = () => ({ className: "", textContent: "", children: [], appendChild(c) { this.children.push(c); } });
  const nodes = {};
  const context = {
    $: (id) => (nodes[id] = nodes[id] || element()),
    document: { createElement: element },
    REGRESSION_RECEIPT_DISPLAY_CAP: 5,
    REGRESSION_HEAD_SHORT_LEN: 7,
    summary
  };
  vm.runInNewContext(HTML.slice(start, end) + "\nrenderLiveRegressionSummary(summary);", context);
  return nodes;
}

const base = { ok: true, available: true, counts: { passed: 2, failed: 1, total: 3, skipped_corrupt: 0 } };

test("shows pass and fail counts for each lane", () => {
  const nodes = render({
    ...base,
    lanes: { unknown: { passed: 0, failed: 1 }, full_core: { passed: 2, failed: 0 } },
    receipts: [{ file: "a.json", status: "failed", head: "a".repeat(40) }]
  });
  assert.match(
    nodes.regressionReceiptsMeta.textContent,
    /full_core: 2 pass \/ 0 fail · unknown: 0 pass \/ 1 fail · Showing latest 5 receipts$/
  );
  // A receipt that names no lane is not presented as the core lane.
  assert.match(nodes.regressionReceiptsPills.children[0].textContent, /· unknown$/);
});

test("still renders a summary without usable lanes", () => {
  for (const lanes of [undefined, null, [{ passed: 1, failed: 0 }]]) {
    const nodes = render({ ...base, lanes, receipts: [] });
    assert.equal(
      nodes.regressionReceiptsMeta.textContent,
      "Passed: 2 · Failed: 1 · Total: 3 · Showing latest 5 receipts"
    );
  }
});
