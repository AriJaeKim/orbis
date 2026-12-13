const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const html = require("node:fs").readFileSync(require.resolve("../web/index.html"), "utf8");
const [script, source] = html.match(/<script id="fwVisibleTimers">([\s\S]*?)<\/script>/);

function setup(t, hidden = false) {
  t.mock.timers.enable({ apis: ["setTimeout", "setInterval"] });
  const document = new EventTarget();
  document.hidden = hidden;
  const api = vm.runInNewContext(source + "\n({fwVisibleInterval, fwStopInterval, fwOnResume})",
    { document, setInterval, clearInterval, setTimeout, clearTimeout });
  return { ...api, document, tick: ms => t.mock.timers.tick(ms), hide(value) {
    document.hidden = value;
    document.dispatchEvent(new Event("visibilitychange"));
  }};
}

test("a tick skips hidden work even before visibilitychange arrives", t => {
  const { document, fwVisibleInterval, hide, tick } = setup(t);
  let calls = 0;
  fwVisibleInterval(() => calls++, 500);
  tick(500);
  assert.equal(calls, 1);
  document.hidden = true;
  tick(500);
  hide(true);
  tick(5000);
  assert.equal(calls, 1);
});

test("rapid transitions debounce and stagger catch-up before normal cadence resumes", t => {
  const { fwVisibleInterval, fwOnResume, hide, tick } = setup(t, true);
  const calls = [];
  fwVisibleInterval(() => calls.push("clock"), 500);
  fwOnResume(() => calls.push("live"));
  tick(1000);
  hide(false);
  tick(80);
  hide(true);
  hide(false);
  tick(99);
  assert.deepEqual(calls, []);
  tick(1);
  assert.deepEqual(calls, ["clock"]);
  tick(35);
  assert.deepEqual(calls, ["clock", "live"]);
  tick(465);
  assert.deepEqual(calls, ["clock", "live", "clock"]);
});

test("closing a view cancels pending catch-up and future ticks", t => {
  const { fwVisibleInterval, fwStopInterval, hide, tick } = setup(t);
  const handle = fwVisibleInterval(() => assert.fail("closed view refreshed"), 50);
  hide(true);
  hide(false);
  fwStopInterval(handle);
  tick(1000);
  hide(true);
  hide(false);
  tick(1000);
});

test("all page intervals use the visibility scheduler", () => {
  assert.doesNotMatch(html.replace(script, ""), /\bsetInterval\s*\(/);
});
