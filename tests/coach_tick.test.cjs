const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");
const source = html.match(/\(function initFleetCoachLoopCard\(\)[\s\S]*?\}\)\(\);/)[0];

function card(fetch, liveData) {
  const elements = {}, listeners = {}, invalidated = [];
  const window = {
    liveData,
    addEventListener(name, fn) { listeners[name] = fn; },
    fwOnReconnect(fn) { listeners.reconnect = fn; },
  };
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
    fetch, document, window, AbortController, clearTimeout,
    fwPanelReadsInvalidate(prefix) { invalidated.push(prefix); },
    fwPanelRead: async path => ({ data: await (await fetch(path, {})).json() }),
    setTimeout(fn) { poll ??= fn; }, fwVisibleInterval() {},
  });
  return { elements, poll, listeners, window, invalidated, document };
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

test("a fresh Coach snapshot skips polling but missing or old data triggers a read", async () => {
  const snapshot = await live("manual", "success").json();
  const calls = [];
  const fetch = async path => { calls.push(path); return live("stale", "success"); };
  const generated_at = new Date().toISOString();
  const { elements, poll } = card(fetch, { ...snapshot, generated_at });
  await poll();
  assert.equal(elements.fwCoachModeTag.textContent, "MANUAL REFRESH");
  assert.deepEqual(calls, []);
  for (const cached of [{ generated_at }, snapshot, { ...snapshot, generated_at: new Date(0).toISOString() }]) {
    const stale = card(fetch, cached);
    await stale.poll();
    assert.equal(stale.elements.fwCoachModeTag.textContent, "STALE");
  }
  assert.deepEqual(calls, Array(3).fill("/v1/live"));
});

// The tick also warms the Coach lesson list and prompt history with read-only GETs (v0.3.4 wiring).
const SIDE_READS = ["/v1/coach/lessons", "/v1/prompt/history"];

test("manual tick posts no lesson decision and refreshes without the live cache", async () => {
  const calls = [];
  const records = [];
  const { elements } = card(async (path, opts) => {
    const req = opts || {};
    calls.push(path);
    records.push({ path, method: req.method, credentials: req.credentials, body: req.body });
    if (SIDE_READS.includes(path)) {
      return { ok: true, json: async () => ({}) };
    }
    if (req.method === "POST") {
      return { ok: true, json: async () => ({ outcome: "success", pending_l2_count: 0 }) };
    }
    return live("manual", "success");
  }, { generated_at: new Date().toISOString(), coach_loop: {} });
  await elements.fwCoachRunTick.click();
  assert.deepEqual(calls, ["/v1/coach/tick", ...SIDE_READS, "/v1/live?refresh=1"]);
  const posts = records.filter(r => r.method === "POST");
  assert.deepEqual(posts.map(r => r.path), ["/v1/coach/tick"], "a tick never proposes or verifies a lesson");
  assert.equal(posts[0].credentials, "same-origin");
  assert.equal(posts[0].body, "{}");
  for (const side of SIDE_READS) {
    const req = records.find(r => r.path === side);
    assert.ok(req, side + " must be requested");
    assert.equal(req.method, undefined, side + " must stay a read");
    assert.equal(req.credentials, "same-origin", side + " must use same-origin credentials");
  }
  assert.equal(elements.fwCoachRunTick.disabled, false);
  assert.match(elements.fwCoachTickResult.textContent, /Refreshed/);
  assert.equal(elements.fwCoachModeTag.textContent, "MANUAL REFRESH");
});

test("an older live snapshot cannot overwrite MANUAL REFRESH on the next scheduled poll", async () => {
  const now = Date.now();
  const snapshot = async (state, offset) => ({
    ...await live(state, "success").json(), generated_at: new Date(now + offset).toISOString(),
  });
  const cached = await snapshot("active", -3000);
  const manual = await snapshot("manual", -1000);
  const calls = [];
  const { elements, poll } = card(async path => {
    calls.push(path);
    const data = path === "/v1/coach/tick" ? { outcome: "success", pending_l2_count: 0 }
      : path.endsWith("?refresh=1") ? manual : cached;
    return { ok: true, json: async () => data };
  }, cached);
  await elements.fwCoachRunTick.click();
  await poll();
  assert.equal(elements.fwCoachModeTag.textContent, "MANUAL REFRESH");
  assert.deepEqual(calls, ["/v1/coach/tick", ...SIDE_READS, "/v1/live?refresh=1", "/v1/live"]);
  Object.assign(cached, await snapshot("active", 0));
  await poll();
  assert.equal(elements.fwCoachModeTag.textContent, "CLOSED-LOOP · ON");
  assert.equal(calls.length, 3 + SIDE_READS.length);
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

test("successful Coach writes refresh immediately, even before a manual tick", async () => {
  const calls = [];
  let approved = 28;
  const h = card(async (path, opts) => {
    calls.push(path);
    if (opts.method === "POST") return { ok: JSON.parse(opts.body).allowed };
    return { json: async () => ({ coach_loop: {
      lessons_enabled: true, active_count: 8, approved_count: approved++, pending_l2_count: 0,
    } }) };
  });
  for (const [op, method] of [["create", "Propose"], ["edit", "Propose"], ["approve", "Verify"], ["reject", "Verify"]]) {
    await h.window["fwCoach" + method + "Lesson"]({ op, allowed: true });
    assert.deepEqual(calls.splice(0), ["/v1/coach/lessons/" + method.toLowerCase(), "/v1/live?refresh=1"]);
    assert.deepEqual(h.invalidated.splice(0), ["/v1/coach/lessons", "/v1/live"]);
    assert.match(h.elements.fwCoachLessonsHdr.textContent, new RegExp((approved + 7) + " live"));
  }
  const denied = await h.window.fwCoachVerifyLesson({ allowed: false });
  assert.equal(denied.ok, false);
  assert.deepEqual(calls, ["/v1/coach/lessons/verify"]);
});

test("Coach panel focus, reconnect, reload and external mutations bypass the live cache", async () => {
  const calls = [];
  const h = card(async path => { calls.push(path); return live("manual", "success"); });
  h.listeners.focus();
  assert.deepEqual(calls, []);
  for (const id of ["tab-fleet", "fleet-coach"]) {
    h.document.getElementById(id).classList = { contains: cls => cls === "is-active" };
  }
  for (const action of [h.listeners.focus, h.listeners.reconnect, h.listeners["fw-tab-change"],
    h.elements.fwCoachReload.click, h.listeners["fw-coach-lessons-changed"], h.poll]) {
    await action();
    await new Promise(resolve => setImmediate(resolve));
    assert.deepEqual(calls.splice(0), ["/v1/live?refresh=1"]);
  }
});

test("an old poll cannot overwrite the post-mutation projection", async () => {
  let resolveOld;
  const h = card(path => {
    if (path === "/v1/live") return new Promise(resolve => { resolveOld = resolve; });
    if (path.endsWith("propose")) return { ok: true };
    return live("manual", "success");
  });
  const oldPoll = h.poll();
  await h.window.fwCoachProposeLesson({});
  resolveOld(live("stale", "success"));
  await oldPoll;
  assert.equal(h.elements.fwCoachModeTag.textContent, "MANUAL REFRESH");
});
