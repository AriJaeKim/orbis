"use strict";
const {test} = require("node:test");
const assert = require("node:assert/strict");
const {bundle} = require("./support/web_page.cjs");
const vm = require("node:vm");
const {openPanel} = require("./operator_panel_fixture.cjs");

const open = (t, respond) => openPanel(t, "modelDriftPanel", "model_drift_panel.js", respond);
const view = () => ({enabled: true, config: {enabled: true, canaries_enabled: false, canary_cooldown_secs: 1800,
  max_canaries_per_day: 12, degraded_enter_health: 0.65, degraded_exit_health: 0.8,
  throttled_enter_error_rate: 0.3, throttled_exit_error_rate: 0.1, recovery_confirm_samples: 5,
  min_state_dwell_secs: 300, catalog_drift_webhook_url: ""},
  models: [{model: "test", provider: "codex", task_kind: "review", samples: 8, state_since_ms: 123,
    load_state: "degraded", health_score: null, reasons: ["<img src=x>"]}]});
const emptyCatalog = () => ({total_count: 0, unacknowledged_count: 0, unacknowledged: [], items: []});

test("inspects drift, acknowledges only this incident, and probes without inventing a turn", async t => {
  const data = view();
  const {root, click, calls, tick, win} = await open(t, path => {
    if (path === "/v1/models/probe") return {probe_status: "observed"};
    if (path === "/v1/models/drift/catalog") return emptyCatalog();
    return data;
  });
  assert.match(root.textContent, /Health unknown/);
  assert.equal(root.querySelector("img"), null);
  await click("Acknowledge in this tab");
  await click("Reset acknowledgment");
  await click("Acknowledge in this tab");
  assert.equal(calls.length, 2);
  assert.deepEqual(calls.map(c => c[0]), ["/v1/models/drift", "/v1/models/drift/catalog"]);
  data.models[0].state_since_ms++;
  await tick();
  assert.match(root.textContent, /Acknowledge in this tab/);
  win.confirm = () => false;
  await click("Probe model");
  assert.equal(calls.length, 4);
  win.confirm = () => true;
  await click("Probe model");
  assert.deepEqual(calls.at(-1), ["/v1/models/probe", "POST", {provider_id: "codex", model_id: "test"}]);
  assert.match(root.textContent, /observed/);
  assert.equal(calls.length, 5);
});

test("treats blocked or corrupt session storage as nothing acknowledged", async t => {
  const data = view();
  const {root, click, tick, win} = await open(t, path => path === "/v1/models/drift/catalog" ? emptyCatalog() : data);
  // The panel only redraws a card when its data changed.
  const redraw = async () => { data.models[0].samples++; await tick(); };
  await click("Acknowledge in this tab");
  const [key] = Object.keys(win.sessionStorage);
  win.sessionStorage.setItem(key, "{broken");
  await redraw();
  await click("Acknowledge in this tab");
  assert.match(root.textContent, /Reset acknowledgment/);
  const denied = () => { throw new win.DOMException("denied", "SecurityError"); };
  win.Storage.prototype.setItem = denied;
  await click("Reset acknowledgment");
  assert.match(root.textContent, /Acknowledgment not saved: browser storage is blocked/);
  win.Storage.prototype.getItem = denied;
  await redraw();
  assert.match(root.textContent, /Acknowledge in this tab/);
  await click("Acknowledge in this tab");
  assert.match(root.textContent, /Acknowledgment not saved: browser storage is blocked/);
});

test("saves only edited thresholds including webhook URL, preserves drafts across polls and submits a measured turn once", async t => {
  const data = view();
  const {calls, input, click, root, tick} = await open(t, (path, method, body) => {
    if (path === "/v1/models/drift/catalog") return emptyCatalog();
    if (method === "PATCH") {
      Object.assign(data.config, body);
      return {ok: true, config: data.config};
    }
    if (method === "POST") return {outcome: {recorded: true}};
    return data;
  });
  input("recovery_confirm_samples", "7");
  input("catalog_drift_webhook_url", "http://127.0.0.1:18777/hook");
  await tick();
  await click("Save drift settings");
  assert.deepEqual(calls.at(-3), [
    "/v1/models/drift/config",
    "PATCH",
    {recovery_confirm_samples: 7, catalog_drift_webhook_url: "http://127.0.0.1:18777/hook"}
  ]);
  input("provider", "codex");
  input("model", "test");
  input("task_kind", "review");
  input("http_status", "429");
  await click("Record observed turn");
  assert.deepEqual(calls.at(-3), ["/v1/models/drift/outcome", "POST",
    {provider: "codex", model: "test", task_kind: "review", http_status: 429}]);
  assert.deepEqual(calls.slice(-2).map(c => c[0]), ["/v1/models/drift", "/v1/models/drift/catalog"]);
  assert.match(root.textContent, /Turn recorded/);
});

test("renders catalog drift alerts safely against HTML injection and supports single and bulk acks", async t => {
  const data = view();
  let unacknowledged = [
    {
      id: "mcd-0123456789abcdef",
      provider: "claudeAgent",
      model_id: "claude-opus-5-6<img src=x onerror=alert(1)>",
      option_signature: "0123456789abcdef",
      kind: "new_model",
      missing_efforts: ["ultracode", "<script>alert(1)</script>"],
      new_options: ["service_tier", "<b>bold</b>"],
      detected_at: "2026-12-21T10:00:00Z",
      acknowledged: false
    },
    {
      id: "mcd-fedcba9876543210",
      provider: "codex",
      model_id: "gpt-6.4-nova",
      option_signature: "fedcba9876543210",
      kind: "schema_changed",
      missing_efforts: ["hyperthink"],
      new_options: [],
      detected_at: "2026-12-21T10:05:00Z",
      acknowledged: false
    }
  ];
  const {root, click, calls} = await open(t, (path, method, body) => {
    if (path === "/v1/models/drift/catalog") {
      return {
        total_count: 2,
        unacknowledged_count: unacknowledged.length,
        unacknowledged: unacknowledged.slice(),
        items: unacknowledged.slice()
      };
    }
    if (path === "/v1/models/drift/catalog/ack" && method === "POST") {
      let acked = 0;
      if (body.all) {
        acked = unacknowledged.length;
        unacknowledged = [];
      } else if (Array.isArray(body.ids)) {
        const idSet = new Set(body.ids);
        const before = unacknowledged.length;
        unacknowledged = unacknowledged.filter(item => !idSet.has(item.id));
        acked = before - unacknowledged.length;
      } else if (body.id) {
        const before = unacknowledged.length;
        unacknowledged = unacknowledged.filter(item => item.id !== body.id);
        acked = before - unacknowledged.length;
      }
      return {ok: true, acknowledged_count: acked, unacknowledged_count: unacknowledged.length};
    }
    return data;
  });

  // Renders unacknowledged alerts and escapes raw HTML tags via textContent.
  assert.match(root.textContent, /Unacknowledged catalog drift 2/);
  assert.match(root.textContent, /New model \/ catalog schema alerts \(2\)/);
  assert.match(root.textContent, /claude-opus-5-6<img src=x onerror=alert\(1\)>/);
  assert.match(root.textContent, /Efforts: ultracode, <script>alert\(1\)<\/script>/);
  assert.match(root.textContent, /Options: service_tier, <b>bold<\/b>/);
  assert.equal(root.querySelector("img"), null);
  assert.equal(root.querySelector("script"), null);
  assert.equal(root.querySelector("b"), null);

  // Single ack posts {id} and refreshes remaining alert.
  await click("Acknowledge");
  assert.deepEqual(calls.at(-3), [
    "/v1/models/drift/catalog/ack",
    "POST",
    {id: "mcd-0123456789abcdef"}
  ]);
  assert.match(root.textContent, /Unacknowledged catalog drift 1/);
  assert.match(root.textContent, /gpt-6\.4-nova/);

  // Bulk ack posts explicit displayed {ids: [...]} and clears alert banner.
  await click("Acknowledge all");
  assert.deepEqual(calls.at(-3), [
    "/v1/models/drift/catalog/ack",
    "POST",
    {ids: ["mcd-fedcba9876543210"]}
  ]);
  assert.match(root.textContent, /Unacknowledged catalog drift 0/);
  assert.doesNotMatch(root.textContent, /New model \/ catalog schema alerts/);
});

test("bulk acknowledge sends only displayed IDs and never silently acks newly-arrived alerts", async t => {
  const data = view();
  let unacknowledged = [
    {
      id: "mcd-1111111111111111",
      provider: "claudeAgent",
      model_id: "claude-opus-5-6",
      option_signature: "1111111111111111",
      kind: "new_model",
      missing_efforts: ["ultracode"],
      new_options: [],
      detected_at: "2026-12-21T10:00:00Z",
      acknowledged: false
    }
  ];
  const {root, click, calls} = await open(t, (path, method, body) => {
    if (path === "/v1/models/drift/catalog") {
      return {
        total_count: unacknowledged.length,
        unacknowledged_count: unacknowledged.length,
        unacknowledged: unacknowledged.slice(),
        items: unacknowledged.slice()
      };
    }
    if (path === "/v1/models/drift/catalog/ack" && method === "POST") {
      assert.equal(body.all, undefined);
      assert.ok(Array.isArray(body.ids));
      const idSet = new Set(body.ids);
      const before = unacknowledged.length;
      unacknowledged = unacknowledged.filter(item => !idSet.has(item.id));
      return {
        ok: true,
        acknowledged_count: before - unacknowledged.length,
        unacknowledged_count: unacknowledged.length
      };
    }
    return data;
  });

  // A brand-new alert arrives on the daemon after the panel rendered.
  unacknowledged.push({
    id: "mcd-2222222222222222",
    provider: "codex",
    model_id: "gpt-6.5-nova",
    option_signature: "2222222222222222",
    kind: "new_model",
    missing_efforts: ["hyperthink"],
    new_options: [],
    detected_at: "2026-12-21T10:02:00Z",
    acknowledged: false
  });

  await click("Acknowledge all");
  assert.deepEqual(calls.at(-3), [
    "/v1/models/drift/catalog/ack",
    "POST",
    {ids: ["mcd-1111111111111111"]}
  ]);
  // Newly-arrived alert must remain unacknowledged and surface immediately after refresh.
  assert.match(root.textContent, /Unacknowledged catalog drift 1/);
  assert.match(root.textContent, /gpt-6\.5-nova/);
  assert.doesNotMatch(root.textContent, /claude-opus-5-6/);
});

test("reports errors and hides outcome submission when monitoring is off", async t => {
  let report = {error: {code: "endpoint_unavailable"}};
  const {root, click, button} = await open(t, path =>
    path === "/v1/models/drift/catalog" ? emptyCatalog() : report);
  assert.match(root.textContent, /endpoint_unavailable/);
  report = {...view(), enabled: false, models: []};
  report.config.enabled = false;
  await click("Refresh");
  assert.equal(button("Record observed turn").closest("details").hidden, true);
  assert.match(root.textContent, /No observed turns/);
});

test("shows unavailable state and retains last alerts when catalog drift request fails", async t => {
  const data = view();
  let catalogReply = {error: {code: "catalog_store_unavailable"}};
  const {root, tick} = await open(t, path =>
    path === "/v1/models/drift/catalog" ? catalogReply : data);

  // Initial failure must never report zero and must show an explicit unavailable notice.
  assert.match(root.textContent, /Unacknowledged catalog drift unavailable/);
  assert.doesNotMatch(root.textContent, /Unacknowledged catalog drift 0/);
  assert.match(root.textContent, /Catalog drift alerts unavailable \([^)]*catalog_store_unavailable\)/);

  // Successful load populates alerts.
  catalogReply = {
    total_count: 1,
    unacknowledged_count: 1,
    unacknowledged: [{
      id: "mcd-1111222233334444",
      provider: "claudeAgent",
      model_id: "claude-opus-5-6",
      option_signature: "1111222233334444",
      kind: "new_model",
      missing_efforts: ["ultracode"],
      new_options: [],
      detected_at: "2026-12-21T10:00:00Z",
      acknowledged: false
    }],
    items: []
  };
  await tick();
  assert.match(root.textContent, /Unacknowledged catalog drift 1/);
  assert.match(root.textContent, /claude-opus-5-6/);
  assert.doesNotMatch(root.textContent, /unavailable/);

  // Subsequent failure retains previously rendered alerts and flags refresh as unavailable.
  catalogReply = {error: {code: "transient_timeout"}};
  await tick();
  assert.match(root.textContent, /Unacknowledged catalog drift 1 \(stale, refresh unavailable\)/);
  assert.doesNotMatch(root.textContent, /Unacknowledged catalog drift 0/);
  assert.match(root.textContent, /Catalog drift refresh unavailable \([^)]*transient_timeout\); showing last known alerts/);
  assert.match(root.textContent, /claude-opus-5-6/);

  // Recovery clears the unavailable notice and restores fresh state.
  catalogReply = emptyCatalog();
  await tick();
  assert.match(root.textContent, /Unacknowledged catalog drift 0/);
  assert.doesNotMatch(root.textContent, /unavailable/);
});

test("main drift failure settles independently and never leaves a stale 0 catalog count", async t => {
  let mainReply = view();
  let catalogReply = emptyCatalog();
  const {root, tick} = await open(t, path =>
    path === "/v1/models/drift/catalog" ? catalogReply : mainReply);

  // Initial healthy poll shows 0.
  assert.match(root.textContent, /Unacknowledged catalog drift 0/);

  // Outage where both main drift and catalog fail must replace the stale 0 with unavailable.
  mainReply = {error: {code: "drift_outage"}};
  catalogReply = {error: {code: "catalog_outage"}};
  await tick();
  assert.match(root.textContent, /drift_outage/);
  assert.match(root.textContent, /Unacknowledged catalog drift unavailable/);
  assert.match(root.textContent, /Catalog drift alerts unavailable \([^)]*catalog_outage\)/);
  assert.doesNotMatch(root.textContent, /Unacknowledged catalog drift 0/);

  // Outage where main drift fails even while catalog responds 200 must also not leave a stale 0.
  catalogReply = emptyCatalog();
  await tick();
  assert.match(root.textContent, /drift_outage/);
  assert.match(root.textContent, /Unacknowledged catalog drift unavailable/);
  assert.doesNotMatch(root.textContent, /Unacknowledged catalog drift 0/);

  // Recovery restores normal summary and 0 count.
  mainReply = view();
  await tick();
  assert.match(root.textContent, /Unacknowledged catalog drift 0/);
  assert.doesNotMatch(root.textContent, /unavailable/);
});

test("window.fwPrivateFetch allows model drift and catalog routes and blocks unknown model paths", async () => {
  const html = bundle("dashboard.js");
  const start = html.indexOf("window.fwPrivateFetch =");
  const end = html.indexOf("window.sendProjectPrompt =", start);
  assert.ok(start > 0 && end > start);
  const calls = [];
  const win = {};
  vm.runInNewContext(html.slice(start, end), {
    window: win,
    URL,
    Headers,
    location: {origin: "https://daemon.test"},
    harnessBearer: "token",
    harnessHeaders: () => ({Authorization: "Bearer token"}),
    fetch: (path, options) => calls.push({path, options})
  });
  for (const [path, method] of [
    ["/v1/models/drift", "GET"],
    ["/v1/models/drift/config", "PATCH"],
    ["/v1/models/drift/outcome", "POST"],
    ["/v1/models/drift/catalog", "GET"],
    ["/v1/models/drift/catalog/ack", "POST"],
    ["/v1/models/probe", "POST"]
  ]) {
    await win.fwPrivateFetch(path, {method});
    assert.equal(calls.at(-1).path, path);
    assert.equal(calls.at(-1).options.headers.get("Authorization"), "Bearer token");
    assert.equal(calls.at(-1).options.redirect, "error");
  }
  for (const bad of [
    "/v1/models/drift/catalog/ack/extra",
    "/v1/models/drift/unknown",
    "/v1/models/other",
    "https://elsewhere.invalid/v1/models/drift/catalog"
  ]) {
    assert.throws(() => win.fwPrivateFetch(bad), /Unexpected private API route/);
  }
});
