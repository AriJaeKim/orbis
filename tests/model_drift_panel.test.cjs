"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const {openPanel} = require("./operator_panel_fixture.cjs");

const open = (t, respond) => openPanel(t, "modelDriftPanel", "model_drift_panel.js", respond);
const view = () => ({enabled: true, config: {enabled: true, canaries_enabled: false, canary_cooldown_secs: 1800,
  max_canaries_per_day: 12, degraded_enter_health: 0.65, degraded_exit_health: 0.8,
  throttled_enter_error_rate: 0.3, throttled_exit_error_rate: 0.1, recovery_confirm_samples: 5, min_state_dwell_secs: 300},
  models: [{model: "test", provider: "codex", task_kind: "review", samples: 8, state_since_ms: 123,
    load_state: "degraded", health_score: null, reasons: ["<img src=x>"]}]});

test("inspects drift, acknowledges only this incident, and probes without inventing a turn", async t => {
  const data = view();
  const {root, click, calls, tick, win} = await open(t, path =>
    path === "/v1/models/probe" ? {probe_status: "observed"} : data);
  assert.match(root.textContent, /Health unknown/);
  assert.equal(root.querySelector("img"), null);
  await click("Acknowledge in this tab");
  await click("Reset acknowledgment");
  await click("Acknowledge in this tab");
  assert.equal(calls.length, 1);
  data.models[0].state_since_ms++;
  await tick();
  assert.match(root.textContent, /Acknowledge in this tab/);
  win.confirm = () => false;
  await click("Probe model");
  assert.equal(calls.length, 2);
  win.confirm = () => true;
  await click("Probe model");
  assert.deepEqual(calls.at(-1), ["/v1/models/probe", "POST", {provider_id: "codex", model_id: "test"}]);
  assert.match(root.textContent, /observed/);
  assert.equal(calls.length, 3);
});

test("saves only edited thresholds, preserves drafts across polls and submits a measured turn once", async t => {
  const data = view();
  const {calls, input, click, root, tick} = await open(t, (path, method, body) => {
    if (method === "PATCH") Object.assign(data.config, body);
    if (method === "POST") return {outcome: {recorded: true}};
    return data;
  });
  input("recovery_confirm_samples", "7");
  await tick();
  await click("Save drift settings");
  assert.deepEqual(calls.at(-2), ["/v1/models/drift/config", "PATCH", {recovery_confirm_samples: 7}]);
  input("provider", "codex");
  input("model", "test");
  input("task_kind", "review");
  input("http_status", "429");
  await click("Record observed turn");
  assert.deepEqual(calls.at(-2), ["/v1/models/drift/outcome", "POST",
    {provider: "codex", model: "test", task_kind: "review", http_status: 429}]);
  assert.deepEqual(calls.at(-1), ["/v1/models/drift", "GET", undefined]);
  assert.match(root.textContent, /Turn recorded/);
});

test("reports errors and hides outcome submission when monitoring is off", async t => {
  let report = {error: {code: "endpoint_unavailable"}};
  const {root, click, button} = await open(t, () => report);
  assert.match(root.textContent, /endpoint_unavailable/);
  report = {...view(), enabled: false, models: []};
  report.config.enabled = false;
  await click("Refresh");
  assert.equal(button("Record observed turn").closest("details").hidden, true);
  assert.match(root.textContent, /No observed turns/);
});
