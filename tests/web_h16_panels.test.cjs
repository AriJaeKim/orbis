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
