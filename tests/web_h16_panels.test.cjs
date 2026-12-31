const assert = require("node:assert/strict");
const test = require("node:test");

const { budgetRows } = require("../web/assets/prompt_budget_panel.js");
const { slotValues, checkedDays } = require("../web/assets/automation_blueprints.js");
const { createPressureTracker, worstPressure } = require("../web/assets/memory_pressure_banner.js");

test("prompt budget never shows an unknown size as zero", () => {
  const rows = budgetRows({
    sections: { stable: { status: "measured", bytes: 0, chars: 0 }, context: { status: "unknown" },
      volatile: { status: "not_applicable" } },
    total_bytes: null,
    total_chars: null,
  });
  assert.deepEqual(rows.map(([, value]) => value), ["0 bytes · 0 characters", "unknown", "not applicable", "unknown"]);
});

test("blank blueprint inputs are left to the daemon defaults", () => {
  assert.deepEqual(slotValues([[{ name: "a" }, ""], [{ name: "b" }, []], [{ name: "c" }, [1]], [{ name: "d" }, "x"]]),
    { c: [1], d: "x" });
  assert.deepEqual(checkedDays([false, true, false, false, false, true, false]), ["mon", "fri"]);
});

test("pressure banner picks the worst reading and needs two agreeing samples", () => {
  const doctor = (memory, disk) => ({ memory: { level: memory }, disk: { level: disk }, daemon: { started_at_ms: 7 } });
  assert.deepEqual(worstPressure(doctor("warning", "critical")), { kind: "disk", level: "critical" });
  assert.equal(worstPressure(doctor("unknown", "ok")), null);
  const sample = createPressureTracker();
  assert.equal(sample(doctor("critical", "ok")), null);
  assert.equal(sample(doctor("critical", "ok")).key, "memory:critical:7");
  assert.equal(sample(doctor("ok", "ok")).key, "memory:critical:7");
  assert.equal(sample(doctor("ok", "ok")), null);
});

test("two critical polls show pressure even when the dashboard installs its private fetch between them", async () => {
  const vm = require("node:vm");
  const filename = require.resolve("../web/assets/memory_pressure_banner.js");
  const calls = [];
  const first = Promise.withResolvers();
  let banner, poll;
  const window = {
    setInterval(fn) { poll = fn; },
    async fetch(url, options) {
      calls.push({ url, options });
      return { ok: true, json: async () => {
        first.resolve();
        return { memory: { level: "critical" } };
      } };
    }
  };
  const document = {
    body: { appendChild(node) { banner = node; } }, addEventListener() {},
    createElement: () => ({ style: {}, setAttribute() {}, addEventListener() {},
      append(...children) { this.children = children; } })
  };
  const deadlines = [];
  const ctx = vm.createContext({ window, document, URL, location: { origin: "https://localhost" },
    AbortSignal: { timeout(ms) { deadlines.push(ms); return AbortSignal.timeout(ms); } }
  });
  vm.runInContext(require("node:fs").readFileSync(filename, "utf8"), ctx, {
    filename, importModuleDynamically: vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER
  });
  await first.promise;
  await new Promise(setImmediate);
  assert.equal(banner.hidden, true);
  const dashboard = require("./support/web_page.cjs").bundle("dashboard.js");
  const start = dashboard.indexOf("window.fwPrivateFetch =");
  vm.runInContext(dashboard.slice(start, dashboard.indexOf("window.sendProjectPrompt =", start)), ctx);
  assert.throws(() => window.fwPrivateFetch("/v1/doctor"), /Unexpected private API route/);
  await poll();
  assert.equal(banner.hidden, false);
  assert.equal(banner.style.display, "flex");
  assert.match(banner.children[0].textContent, /Host memory is critically low/);
  assert.deepEqual(calls.map(c => c.url), ["/v1/doctor", "/v1/doctor"]);
  assert.equal(deadlines.length, 2);
  assert.ok(deadlines.every(ms => ms > 0 && ms < 60_000));
  for (const { options } of calls) {
    assert.equal(options.method ?? "GET", "GET");
    assert.equal(options.credentials, "same-origin");
    assert.equal(options.redirect, "error");
    assert.equal(options.cache, "no-store");
    assert.ok(options.signal instanceof AbortSignal);
  }
});
