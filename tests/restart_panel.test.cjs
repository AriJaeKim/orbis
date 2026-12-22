"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const fs = require("node:fs");
const {openPanel} = require("./operator_panel_fixture.cjs");

const zero = {admission_permits: 0, prompts: 0, delegates: 0, harness_runs: 0, scripts: 0,
  journal_workers: 0, mailbox_sends: 0, callbacks: 0};
const view = overrides => ({restart: {supported: true, unsupported_reason: null, state: "serving",
  request_id: null, remaining_ms: null, on_deadline: null, census: null, last_outcome: null,
  last_restart: null, ...overrides}});
const draining = overrides => view({state: "draining", request_id: "r1", remaining_ms: 90_000,
  on_deadline: "reopen", census: {...zero, prompts: 2, delegates: null}, ...overrides});
const open = (t, respond) => openPanel(t, "restartPanel", "restart_panel.js", respond);
const visible = root => [...root.querySelectorAll("button")]
  .filter(b => !b.hidden && b.textContent !== "Refresh").map(b => b.textContent);

test("requests a restart, shows what is still running and cancels it", async t => {
  let current = view();
  const {root, calls, click} = await open(t, (path, method) => {
    if (method === "POST") current = path.endsWith("cancel") ? view({last_outcome: "cancelled"}) : draining();
    return current;
  });
  assert.deepEqual(calls[0], ["/v1/updater/status", "GET", undefined]);
  assert.deepEqual(visible(root), ["Restart when idle"]);
  await click("Restart when idle");
  assert.deepEqual(calls.at(-1), ["/v1/updater/restart-when-idle", "POST", {}]);
  assert.match(root.textContent, /Still running: 2 prompts, unknown delegates 90 s left/);
  assert.deepEqual(visible(root), ["Cancel restart", "Restart now"]);
  await click("Cancel restart");
  assert.deepEqual(calls.at(-1), ["/v1/updater/restart-cancel", "POST", {request_id: "r1"}]);
  assert.match(root.textContent, /restart request was cancelled/);
});

test("restarting now needs confirmation", async t => {
  const {root, win, calls, click} = await open(t, (path, method) =>
    method === "POST" ? draining({state: "cutover"}) : draining());
  win.confirm = () => false;
  await click("Restart now");
  assert.equal(calls.length, 1);
  win.confirm = () => true;
  await click("Restart now");
  assert.deepEqual(calls.at(-1), ["/v1/updater/restart-force", "POST",
    {request_id: "r1", interrupt_running_work: true}]);
  assert.deepEqual(visible(root), []);
});

test("shows the restart state beside an updater error", async t => {
  const {root} = await open(t, () => ({error: {code: "managed_updates_disabled"},
    ...view({last_restart: {outcome: "launch_failed", error: "<img src=x>"}})}));
  assert.match(root.textContent, /could not start\. <img src=x>/);
  assert.equal(root.querySelector("img"), null);
  assert.deepEqual(visible(root), ["Restart when idle"]);
});

test("explains why a restart is unsupported", async t => {
  const {root, button} = await open(t, () => view({supported: false, unsupported_reason: "run_overrides"}));
  assert.match(root.textContent, /one-off options/);
  assert.equal(button("Restart when idle").disabled, true);
});

test("GPU text never turns an unknown size into a number", () => {
  const host = {};
  new Function("window", fs.readFileSync("web/assets/gpu_memory.js", "utf8"))(host);
  const text = host.fwGpuMemoryText;
  assert.equal(text(undefined), "Unknown (not reported)");
  assert.equal(text({state: "timed_out", reason: "no answer", adapters: []}), "Unknown (no answer)");
  assert.equal(text({state: "ready", reason: null, adapters: []}), "Unknown (no graphics adapter found)");
  const gib = 1024 ** 3;
  assert.equal(text({state: "ready", adapters: [
    {name: "GPU A", dedicated_bytes: 8 * gib, shared_bytes: 0, software: false},
    {name: "GPU B", dedicated_bytes: null, shared_bytes: null, software: true},
  ]}), "GPU A · 8.0 GB dedicated, 0.0 GB shared; GPU B (software) · memory unknown");
});
