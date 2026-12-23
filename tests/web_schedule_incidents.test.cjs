const assert = require("node:assert/strict");
const test = require("node:test");

const { incidentTitle, incidentDetail, incidentsPanel } = require("../web/assets/schedule_incidents.js");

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

const V1_ROUTES = {
  getSchedulesIncidents: "/v1/schedules/incidents",
  patchSchedulesIncidentsId: "/v1/schedules/incidents/{id}",
};

/** The card on plain-object nodes, over a daemon that answers with `reply()`. */
function panel(reply) {
  const el = (tag, text) => ({
    tag, textContent: text ?? "", children: [],
    append(...nodes) { this.children.push(...nodes); },
    replaceChildren(...nodes) { this.children = nodes; },
  });
  const button = (label, click) => Object.assign(el("button", label), { click });
  const calls = [];
  const request = async (path, method = "GET", payload) => {
    calls.push([method, path, payload]);
    return reply(method, payload);
  };
  const content = el("div");
  const refresh = incidentsPanel(content, (action) => action(), { el, button, request }, V1_ROUTES);
  const [note, list] = content.children;
  const buttons = () => list.children[0].children.filter((node) => node.tag === "button");
  return { refresh, calls, note, list, buttons };
}

test("acknowledging and resolving reload the card straight away", async () => {
  let current = row;
  const view = panel((method, payload) => {
    if (method === "PATCH") current = { ...current, status: payload.status, resolution: "manual", resolved_at_ms: 9 };
    return { incidents: [current], unresolved_count: current.status === "resolved" ? 0 : 1 };
  });
  await view.refresh();
  assert.deepEqual(view.buttons().map((node) => node.textContent), ["Acknowledge", "Resolve"]);

  view.calls.length = 0;
  assert.equal(await view.buttons()[0].click(), "Incident acknowledged");
  assert.deepEqual(view.calls, [
    ["PATCH", "/v1/schedules/incidents/3", { status: "acknowledged" }],
    ["GET", "/v1/schedules/incidents", undefined],
  ]);
  assert.deepEqual(view.buttons().map((node) => node.textContent), ["Resolve"]);
  assert.equal(view.note.textContent, "1 unresolved");

  assert.equal(await view.buttons()[0].click(), "Incident resolved");
  assert.deepEqual(view.buttons(), []);
  assert.equal(view.note.textContent, "0 unresolved");
});

test("a missing count or time is not shown as undefined or 1970", async () => {
  const rows = [{ ...row, opened_at_ms: null, last_failure_at_ms: undefined }, { ...row, id: 4, status: "resolved" }];
  const view = panel(() => ({ incidents: rows }));
  await view.refresh();
  assert.equal(view.note.textContent, "1 unresolved");
  assert.equal(view.list.children[0].children[1].textContent,
    "Opened at an unknown time · last failure at an unknown time");
});
