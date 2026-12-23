const assert = require("node:assert/strict");
const test = require("node:test");

const { incidentTitle, incidentDetail } = require("../web/assets/schedule_incidents.js");

const row = {
  id: 3, schedule_id: "sched_1", schedule_name: "Nightly sweep", kind: "timeout", status: "open", reason: null,
  failure_count: 1, opened_at_ms: 1, last_failure_at_ms: 2, acknowledged_at_ms: null, resolved_at_ms: null, resolution: null,
};
const at = (ms) => "t" + ms;

test("an incident title names the schedule, the kind and the count", () => {
  assert.equal(incidentTitle(row), "Nightly sweep · Timed out · 1 failure");
  assert.equal(incidentTitle({ ...row, schedule_name: "", kind: "later_kind", failure_count: 2 }), "sched_1 · Failed · 2 failures");
});

test("an incident detail leaves out what the daemon does not know", () => {
  assert.equal(incidentDetail(row, at), "Opened t1 · last failure t2");
  assert.equal(
    incidentDetail({ ...row, reason: "provider_error", status: "acknowledged", acknowledged_at_ms: 5 }, at),
    "Opened t1 · last failure t2 · reason: provider error · acknowledged t5");
  assert.equal(
    incidentDetail({ ...row, status: "resolved", resolution: "recovered", resolved_at_ms: 9 }, at),
    "Opened t1 · last failure t2 · recovered t9");
});
