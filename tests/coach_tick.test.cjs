const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");
const source = html.match(/\(function initFleetCoachLoopCard\(\)[\s\S]*?\}\)\(\);/)[0];

function card(fetch) {
  const elements = {};
  let poll;
  const document = {
    getElementById(id) {
      return elements[id] ??= {
        addEventListener(name, fn) { this[name] = fn; },
        replaceChildren() {}, appendChild() {},
      };
    },
    createElement() { return {}; },
  };
  vm.runInNewContext(source, {
    fetch, document, window: {}, AbortController, clearTimeout,
    setTimeout(fn) { poll ??= fn; }, fwVisibleInterval() {},
  });
  return { elements, poll };
}

const live = (tick_state, last_outcome, tick_source) => ({ ok: true, json: async () => ({
  coach_loop: { enabled: true, closed_loop: true, tick_source, tick_state, last_outcome,
    active_count: 0, approved_count: 0, pending_l2_count: 0 },
}) });

test("off, stale and legacy configuration never advertise automatic activity", async () => {
  for (const [state, outcome, badge] of [
    ["active", "off", "TICKER OFF"], ["stale", "success", "STALE"],
    [undefined, "success", "IDLE"], ["manual", "success", "MANUAL REFRESH"],
  ]) {
    const { elements, poll } = card(async () => live(state, outcome));
    await poll();
    assert.equal(elements.fwCoachModeTag.textContent, badge);
    assert.doesNotMatch(elements.fwCoachSummary.textContent, /\bactive\b/i);
  }
});

test("manual tick posts no lesson decision and refreshes without the live cache", async () => {
  const calls = [];
  const { elements } = card(async (path, opts) => {
    calls.push(path);
    if (opts.method === "POST") {
      assert.equal(opts.credentials, "same-origin");
      assert.equal(opts.body, "{}");
      return { ok: true, json: async () => ({ outcome: "success", pending_l2_count: 0 }) };
    }
    return live("manual", "success");
  });
  await elements.fwCoachRunTick.click();
  assert.deepEqual(calls, ["/api/coach/tick", "/api/live?refresh=1"]);
  assert.equal(elements.fwCoachRunTick.disabled, false);
  assert.match(elements.fwCoachTickResult.textContent, /Refreshed/);
  assert.equal(elements.fwCoachModeTag.textContent, "MANUAL REFRESH");
});

test("tick displays both daemon error envelopes and intake diagnostics", async () => {
  for (const [status, error, reason] of [[409, {code:"coach_busy"}, "coach_busy"],
    [503, "tick.loop.dispatch: queue closed", "queue closed"]]) {
    const { elements } = card(async (_, opts) => opts.method === "POST"
      ? {ok:false, status, json: async () => ({error})} : live("stale", "error"));
    await elements.fwCoachRunTick.click();
    assert.ok(elements.fwCoachTickResult.textContent.includes("HTTP " + status));
    assert.ok(elements.fwCoachTickResult.textContent.includes(reason));
    assert.equal(elements.fwCoachRunTick.disabled, false);
  }
});

test("manual refresh is distinct from automatic intake", async () => {
  const { elements, poll } = card(async () => live("manual", "success"));
  await poll();
  assert.match(elements.fwCoachSummary.textContent, /No automatic intake recorded.*Manual refresh: success/);
});

test("failed and stale refreshes retain their source", async () => {
  for (const [state, outcome, badge] of [["idle", "error", "IDLE"], ["stale", "success", "STALE"]]) {
    for (const source of ["manual", "auto"]) {
      const { elements, poll } = card(async () => live(state, outcome, source));
      await poll();
      assert.equal(elements.fwCoachModeTag.textContent, badge);
      const label = source === "manual" ? "Manual refresh" : "Last tick";
      assert.ok(elements.fwCoachSummary.textContent.includes(label + ": " + outcome));
    }
  }
});

test("tick button and live status share a spaced wrapping row", () => {
  const row = html.match(/<div style="[^"]*">\s*<button [^>]*id="fwCoachRunTick"[\s\S]*?<\/div>/)[0];
  assert.match(row, /display:flex;align-items:center;flex-wrap:wrap;gap:12px/);
  assert.match(row, /class="mini-btn" id="fwCoachRunTick">Run Tick Now<\/button>/);
  assert.match(row, /<span role="status" class="section-sub" id="fwCoachTickResult"/);
});
