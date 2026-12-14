"use strict";
// Regression tests for the web/daemon contract gaps found by the feature-reality audit
// (gaps #1 engine Apply, #2 RAG selector, #9 unmatched routes, #10 verification wording).
const { test } = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");

const html = fs.readFileSync("web/index.html", "utf8").replace(/\r\n/g, "\n");
const rust = (f) => fs.readFileSync("rust/crates/fw-daemon/src/" + f, "utf8");
const httpRs = rust("http.rs");
const modular = rust("modular_choices.rs");

function between(start, end, from = 0) {
  const a = html.indexOf(start, from);
  assert.notEqual(a, -1, "missing start marker: " + start);
  const b = html.indexOf(end, a + start.length);
  assert.notEqual(b, -1, "missing end marker: " + end);
  return html.slice(a, b);
}
const flush = () => new Promise((resolve) => setImmediate(resolve));
const jsonRes = (status, body) => ({ ok: status >= 200 && status < 300, status, json: async () => body, text: async () => JSON.stringify(body) });

test("every dashboard <script> parses", () => {
  let count = 0;
  for (const [, attrs, source] of html.matchAll(/<script\b([^>]*)>([\s\S]*?)<\/script>/gi)) {
    if (/json|importmap/.test(attrs)) continue;
    new vm.Script(source);
    count++;
  }
  assert.ok(count > 5);
});

// ───────────── Gap #1: Engine settings never claim "Applied" on rejection ─────────────
const toggleSrc = between("  async function postToggles(update) {\n    if (FWX_DEMO)", "  function queueToggles");
function runToggles(fetchImpl) {
  const ctx = { FWX_DEMO: false, fetch: fetchImpl, JSON, String };
  return vm.runInNewContext(toggleSrc + "\npostToggles", ctx);
}

test("postToggles surfaces the daemon's rejection code and never reports ok on a 4xx", async () => {
  const post = runToggles(async () => jsonRes(400, { error: { code: "invalid_request" } }));
  const r = await post({ engine_settings: { controls: {} } });
  assert.equal(r.ok, false);
  assert.match(r.error, /HTTP 400 invalid_request/);
});

test("postToggles requires 2xx and ok:true; offline and malformed answers are failures", async () => {
  assert.equal((await runToggles(async () => jsonRes(200, { ok: true, toggles: {} }))({})).ok, true);
  assert.equal((await runToggles(async () => jsonRes(200, {}))({})).ok, false);
  assert.equal((await runToggles(async () => jsonRes(200, { ok: "yes" }))({})).ok, false);
  assert.equal((await runToggles(async () => ({ ok: true, status: 200, json: async () => { throw new Error("x"); } }))({})).ok, false);
  const offline = await runToggles(async () => { throw new Error("net"); })({});
  assert.deepEqual([offline.ok, offline.error], [false, "offline"]);
});

test("engine Apply only shows Applied after the daemon accepted, and stays dirty otherwise", () => {
  const handler = between('applyBtn.addEventListener("click", async () => {', 'resetBtn.addEventListener("click"');
  const reject = handler.indexOf("if (!r.ok)");
  assert.ok(reject > 0, "rejection branch missing");
  const rejectBranch = handler.slice(reject, handler.indexOf("return;", reject) + 7);
  assert.match(rejectBranch, /Not applied/);
  assert.doesNotMatch(rejectBranch, /Applied \"|baseline = now|touched\.clear|onApplied|store\.set/);
  const tail = handler.slice(handler.indexOf("return;", reject));
  assert.match(tail, /store\.set\(KEYS\.engine/);
  assert.match(tail, /baseline = now/);
  assert.match(tail, /✓ Applied/);
  assert.doesNotMatch(handler, /saved locally|Applied \(local\)|demo \(saved on this device\)/);
  assert.equal((handler.match(/✓ Applied/g) || []).length, 1);
});

test("Engine Apply leaves invalid disk input unsaved before collecting a request", async () => {
  const handler = between('applyBtn.addEventListener("click", async () => {', 'resetBtn.addEventListener("click"');
  let click, checked = false;
  vm.runInNewContext(handler, {applyBtn:{addEventListener: (_, fn) => click = fn},
    dirtyKeys: () => ["#settingsDiskGateInput"], $: id => ({reportValidity() {
      checked = id === "settingsDiskGateInput";
      return false;
    }})});
  await click();
  assert.equal(checked, true);
});

test("Engine prefill and Apply exclude sample hosts, unrelated forms and routing defaults", () => {
  const field = { value: "" }, window = {};
  const state = {proEnv:{tailscale:{hosts:""}}};
  const ctx = vm.createContext({window, state, document:{}, $: id => id === "settingsTailscaleHostsInput" ? field : null});
  vm.runInContext(between("  function cleanTailnetHosts", "  function cloneProEnv") +
    between("  function renderLiveTailscaleStatus", "  async function fetchLiveTailscaleStatus"), ctx);
  ctx.renderLiveTailscaleStatus({available:true, self_dns_name:"pc.tail.ts.net."});
  assert.equal(field.value, "pc.tail.ts.net");
  field.value = "lab, workstation.example.com, linux-ci.example.com";
  ctx.renderLiveTailscaleStatus({available:true, self_host:"other"});
  const now = {"#settingsTailscaleHostsInput":field.value, "#settingsDiskGateInput":"50",
    "#settingsTailscaleToggle":true, "#settingsPhoneBridgeToggle":false, "#password":"private"};
  window.fwUxW2 = {collectEngine: () => ({engine_settings: { parallel_streams:null,
    slot_refill: {enabled:false,min_active_streams:4}}, limits:{max_open_prs:5}, routing_rules:[{}]})};
  ctx.snapshot = () => now;
  const payload = vm.runInContext(between("      const now = snapshot(), w2", "      applyBtn.disabled = true;") + "payload", ctx);
  assert.deepEqual(JSON.parse(JSON.stringify(payload)), {engine_settings:{disk_free_gb:50,
    tailscale_hosts:"lab", tailscale_enabled:true, phone_https_bridge:false,
    limits:{max_open_prs:5}, parallel_streams:null, slot_refill:{enabled:false,min_active_streams:4}}});
});

test("Orbit reports configured, disabled, overlay only and unavailable guard states", () => {
  const source = between("  const SAFETY_TO_HOOK_KEY =", "  function renderGuardSettings()") +
    between("      const guards = guardModules(hooks), knownGuards =", "      const runLen =");
  for (const [available, enabled, status, selected = true] of [[true,true,"CONFIGURED ON"], [true,true,"NONE SELECTED",false], [true,false,"OFF"],
    [true,null,"SETTINGS"], [false,null,"UNKNOWN"]]) {
    let reading;
    vm.runInNewContext(source, {hooks:{available, enabled, modules:[{key:"guard_commands",enabled:selected}]},
      setN: (_, data) => reading = data});
    assert.equal(reading.status, status);
    assert.equal(reading.isUnknown, !available);
    assert.match(reading.desc, /Enforcement unverified/);
  }
});

// ───────────── Gap #2: RAG selector aligns with /v1/rag/engine ─────────────
const rustRagIds = [...modular.matchAll(/Self::\w+ => "([a-z0-9_]+)",/g)].map((m) => m[1]);

test("RAG engine ids in the web UI are exactly the daemon's RagEngineType ids", () => {
  assert.deepEqual([...rustRagIds].sort(), ["binary_compact_1bit", "external_http", "fts5_keyword_only", "hybrid_bge_small", "off"]);
  const grid = [...html.matchAll(/data-rag-engine="([^"]+)"/g)].map((m) => m[1]);
  const select = [...between('id="fwEngineRagEngineSelect"', "</select>").matchAll(/<option value="([^"]+)"/g)].map((m) => m[1]);
  const labels = [...between("const RAG_ENGINE_LABELS = {", "};").matchAll(/^\s*(\w+):/gm)].map((m) => m[1]);
  for (const ids of [grid, select, labels]) assert.deepEqual([...ids].sort(), [...rustRagIds].sort());
  assert.doesNotMatch(html, /hybrid_fts5_bge|binary_1bit_compact|custom_http|custom_url/);
});

test("RAG request body uses the daemon's field names (engine, external_url)", () => {
  assert.match(modular, /pub struct RagEngineUpdate \{\s*pub engine: String,\s*#\[serde\(default\)\]\s*pub external_url: Option<String>,/);
  const src = between("  async function applyRagEngine(", "  if (ragEngineGrid) {");
  const run = async (choice, url, reply) => {
    const sent = [];
    const status = [];
    const ctx = {
      selectedRagEngine: null, activeRagEngine: null, syncRagEngineControls() {}, setStatus: (_el, msg, tone) => status.push([msg, tone]),
      ragApplyBtn: { disabled: false }, engRagApplyBtn: { disabled: false }, ragStatus: {}, engRagStatus: {}, engRagSelect: null,
      RAG_ENGINE_LABELS: { hybrid_bge_small: "H", external_http: "E", off: "Off" }, toast() {}, JSON, String,
      apiJson: async (path, opts) => { sent.push([path, JSON.parse(opts.body)]); return reply; }
    };
    const fn = vm.runInNewContext(src + "\napplyRagEngine", ctx);
    await fn(choice, url);
    return { sent, status, ctx };
  };
  return (async () => {
    let r = await run("external_http", " http://127.0.0.1:6333 ", { ok: true, status: 200, data: { ok: true, engine: "external_http", external_url: "http://127.0.0.1:6333" } });
    assert.deepEqual(r.sent, [["/v1/rag/engine", { engine: "external_http", external_url: "http://127.0.0.1:6333" }]]);
    assert.equal(r.ctx.activeRagEngine, "external_http");
    assert.equal(r.status.at(-1)[1], "is-ok");

    r = await run("hybrid_bge_small", "ignored", { ok: true, status: 200, data: { ok: true, engine: "hybrid_bge_small" } });
    assert.deepEqual(r.sent[0][1], { engine: "hybrid_bge_small" });

    r = await run("external_http", "", { ok: false, status: 400, data: { error: { code: "external_url_required" } } });
    assert.equal(r.ctx.activeRagEngine, null);
    assert.equal(r.status.at(-1)[0], "Apply failed: external_url_required");
    assert.equal(r.status.at(-1)[1], "is-err");

    r = await run("off", "", { ok: true, status: 200, data: { engine: "weird" } });
    assert.equal(r.ctx.activeRagEngine, null, "an unrecognised 200 body is not a success");
    assert.equal(r.status.at(-1)[1], "is-err");
  })();
});

test("RAG GET reads the daemon's external_url field", () => {
  assert.match(modular, /"external_url": config\.external_url,\s*"updated_at_ms"/);
  assert.match(between("  async function fetchRagEngine()", "  async function applyRagEngine("), /res\.data\.external_url/);
});

// ───────────── Gap #9: no web action targets an unmatched daemon route ─────────────
test("removed unmatched targets stay removed and the delegate list uses the real route", () => {
  assert.doesNotMatch(html, /\/api\/providers\/install|\/api\/t3-schedules|\/api\/delegates/);
  assert.match(httpRs, /"\/v1\/delegates" => Some\(Resource::Delegates\)/);
  assert.match(between("async function refreshOrchSubagentStrip()", "]);"), /fwPanelRead\("\/v1\/delegates\?limit=500"\)/);
  for (const dead of ["/api/providers/install", "/api/t3-schedules", "/api/delegates"]) assert.ok(!httpRs.includes('"' + dead), dead + " has no daemon route; the web must not call it");
});

test("provider update/install opens the manual script instead of probing a missing route", () => {
  const handler = between("installBtn.addEventListener(", "copyCmdBtn.addEventListener(");
  assert.match(handler, /openScriptModal\(r\.provider, plat, installBtn\)/);
  assert.doesNotMatch(handler, /fetch\(|installStatus/);
});

test("T3 scheduled tasks are read-only: no write controls or requests are offered", async () => {
  const t3 = between("  const T3S = {", "  function t3SchedLabel");
  assert.match(t3, /writable: false/);
  const call = between("  async function t3Call()", "\n", html.indexOf("  async function t3Call()"));
  await assert.rejects(vm.runInNewContext("(" + call.replace(/^\s*async function t3Call/, "async function") + ")", { T3S: { roNote: "ro" }, Error })(), /ro/);
  assert.match(between("      if (id && T3S.writable", "const sw"), /T3S\.writable/);
  assert.match(between("    } else if (!isFw && !T3S.writable) {", "} else if (item.task_id"), /T3S\.roNote/);
  assert.match(between("} else if (item.task_id && !FWX_W4_DEMO) {", "wrap.appendChild(acts);"), /t3Action/);
});

// ───────────── Gap #10: verified/connected only when the backend confirms ─────────────
function coreHarness(fetchImpl) {
  const src = between("  function validateCoreEndpoint(rawVal) {", "  function renderCoreConnect(");
  const toasts = [];
  const statusEl = { className: "", textContent: "" };
  const input = { value: "" };
  const state = { coreConfig: { mode: "bundled", endpoint: "", verified: false } };
  const ctx = {
    state, fetch: fetchImpl, AbortSignal, JSON, String, RegExp, Object, document: {}, showToast: (m) => toasts.push(m),
    savePass3State() {}, saveLivePrefs() {}, renderCoreConnect() {}, renderCoreConnect_preserve: null,
    $: (id) => (id === "coreCustomStatus" ? statusEl : (id === "customCoreEndpoint" ? input : null)),
    ENCRYPTION_META: {}
  };
  const verify = vm.runInNewContext(src + "\nverifyCustomCoreEndpoint", ctx);
  return { verify, state, toasts, statusEl, input };
}

test("custom core: syntactically valid http endpoint is NOT verified until /healthz confirms", async () => {
  const calls = [];
  const h = coreHarness(async (url) => { calls.push(url); return jsonRes(200, { ok: true, engine: "fw-daemon" }); });
  h.input.value = "http://127.0.0.1:7842/";
  await h.verify("customCoreEndpoint");
  assert.deepEqual(calls, ["http://127.0.0.1:7842/healthz"]);
  assert.equal(h.state.coreConfig.verified, true);
  assert.equal(h.state.coreConfig.note, "");
  assert.match(h.toasts.at(-1), /^Connected to http:\/\/127\.0\.0\.1:7842\/$/);
});

test("custom core: ws endpoints probe the matching http(s) /healthz", async () => {
  const calls = [];
  const h = coreHarness(async (url) => { calls.push(url); return jsonRes(200, { ok: true, engine: "fw" }); });
  h.input.value = "wss://core.example.com:9000";
  await h.verify("customCoreEndpoint");
  assert.deepEqual(calls, ["https://core.example.com:9000/healthz"]);
});

test("custom core: unreachable, HTTP error, wrong body and CORS block all stay unverified with a reason", async () => {
  for (const [impl, reason] of [
    [async () => { throw new TypeError("Failed to fetch"); }, /unreachable or blocked/],
    [async () => jsonRes(503, { error: "x" }), /HTTP 503/],
    [async () => jsonRes(200, { ok: true }), /unexpected \/healthz response/],
    [async () => jsonRes(200, { ok: false, engine: "x" }), /unexpected \/healthz response/],
    [async () => jsonRes(200, "not-an-object"), /unexpected \/healthz response/]
  ]) {
    const h = coreHarness(impl);
    h.input.value = "http://unreachable.test:7842";
    await h.verify("customCoreEndpoint");
    assert.equal(h.state.coreConfig.verified, false);
    assert.match(h.state.coreConfig.note, reason);
    assert.doesNotMatch(h.toasts.at(-1), /^Connected|demo/i);
  }
});

test("custom core: binary paths and unix sockets cannot be verified from a browser", async () => {
  let fetched = 0;
  for (const value of ["/usr/local/bin/fw-core", "unix:///run/fw.sock"]) {
    const h = coreHarness(async () => { fetched++; return jsonRes(200, { ok: true, engine: "x" }); });
    h.input.value = value;
    await h.verify("customCoreEndpoint");
    assert.equal(h.state.coreConfig.verified, false);
    assert.match(h.state.coreConfig.note, /cannot be checked from the browser/);
  }
  assert.equal(fetched, 0);
});

test("custom core: invalid endpoints fail closed and a saved 'verified' flag is never restored", () => {
  assert.match(html, /state\.coreConfig\.verified = false; \/\* a handshake is per session/);
  assert.doesNotMatch(html, /Verified & connected \(demo\)|Connected \(Demo\)|Handshake verified/);
});

function licenseHarness(fetchImpl) {
  const src = between("  function setLicenseTag(text, ok) {", "  /* ──────────────────────────────────────────────────────────\n     COMPOSER");
  const toasts = [];
  const ribbon = { classList: { add(c) { this.hidden = c === "is-hidden"; }, hidden: false } };
  const els = {
    honorRibbon: ribbon,
    settingsLicenseTag: { textContent: "Personal Live", className: "tag ok" },
    settingsLicenseBtn: { textContent: "Unlock" }
  };
  const state = { licensed: false };
  const ctx = { state, fetch: fetchImpl, JSON, String, $: (id) => els[id] || null, showToast: (m) => toasts.push(m) };
  const api = vm.runInNewContext(src + "\n({unlockLicense, refreshLicenseTag})", ctx);
  return { ...api, state, toasts, els };
}

test("About only labels missing licenses unlocked under local fallback", async () => {
  for (const [status, perpetual_fallback, expected] of [["missing", true, "Local · Unlocked"],
    ["missing", false, "License missing"], ["expired", true, "License expired"]]) {
    const ui = licenseHarness(async () => jsonRes(200, {status, perpetual_fallback, valid:false}));
    await ui.refreshLicenseTag();
    assert.equal(ui.els.settingsLicenseTag.textContent, expected);
    assert.equal(ui.state.licensed, false);
  }
});

test("license: a plausible-looking key is not 'verified' unless the daemon says it is valid", async () => {
  const bodies = [];
  const rejected = licenseHarness(async (url, opts) => { bodies.push([url, opts.method, opts.body]); return jsonRes(400, { error: { code: "invalid_license" } }); });
  await rejected.unlockLicense("  FW4-HONOR-9274-UNLOCK ");
  assert.deepEqual(bodies, [["/v1/license/import", "POST", "FW4-HONOR-9274-UNLOCK"]]);
  assert.equal(rejected.state.licensed, false);
  assert.equal(rejected.els.honorRibbon.classList.hidden, false);
  assert.match(rejected.toasts.at(-1), /License not verified: invalid_license/);
  assert.doesNotMatch(rejected.toasts.at(-1), /FW4-HONOR/, "never echo key material");
  assert.equal(rejected.els.settingsLicenseBtn.textContent, "Unlock");

  const expired = licenseHarness(async () => jsonRes(200, { status: "expired", valid: false }));
  await expired.unlockLicense("signed-license-json");
  assert.equal(expired.state.licensed, false);
  assert.match(expired.toasts.at(-1), /not verified: license expired/);

  const down = licenseHarness(async () => { throw new Error("net"); });
  await down.unlockLicense("signed-license-json");
  assert.equal(down.state.licensed, false);
  assert.match(down.toasts.at(-1), /daemon unreachable/);

  const empty = licenseHarness(async () => { throw new Error("must not be called"); });
  await empty.unlockLicense("   ");
  assert.equal(empty.state.licensed, false);
});

test("license: daemon-confirmed valid license is the only path to Licensed/Verified", async () => {
  const ok = licenseHarness(async () => jsonRes(200, { status: "valid", valid: true, edition: "pro" }));
  await ok.unlockLicense("signed-license-json");
  assert.equal(ok.state.licensed, true);
  assert.equal(ok.els.honorRibbon.classList.hidden, true);
  assert.equal(ok.els.settingsLicenseTag.textContent, "Licensed");
  assert.equal(ok.els.settingsLicenseBtn.textContent, "Verified");
  assert.match(ok.toasts.at(-1), /verified by the daemon \(pro\)/);
});

test("license tag reflects daemon status or an explicit unknown, never a static claim", async () => {
  const valid = licenseHarness(async (url) => { assert.equal(url, "/v1/license"); return jsonRes(200, { status: "valid", valid: true }); });
  await valid.refreshLicenseTag();
  assert.deepEqual([valid.els.settingsLicenseTag.textContent, valid.els.settingsLicenseTag.className], ["Licensed", "tag ok"]);
  const missing = licenseHarness(async () => jsonRes(200, { status: "missing", valid: false }));
  await missing.refreshLicenseTag();
  assert.deepEqual([missing.els.settingsLicenseTag.textContent, missing.els.settingsLicenseTag.className], ["License missing", "tag amber"]);
  for (const impl of [async () => { throw new Error("x"); }, async () => jsonRes(503, { error: { code: "license_unavailable" } }), async () => jsonRes(200, {})]) {
    const h = licenseHarness(impl);
    await h.refreshLicenseTag();
    assert.deepEqual([h.els.settingsLicenseTag.textContent, h.els.settingsLicenseTag.className], ["License status unknown", "tag amber"]);
  }
  assert.match(httpRs, /"\/v1\/license" => Some\(Resource::License\)/);
  assert.match(httpRs, /LICENSE_IMPORT_PATH: &str = "\/v1\/license\/import"/);
  assert.doesNotMatch(html, /FW4-HONOR-9274-UNLOCK|clean\.length < 4/);
  await flush();
});

test("custom core: a stale /healthz success cannot mark a newer endpoint verified", async () => {
  let releaseA;
  const fetchImpl = async (url) => {
    if (url.startsWith("http://a.test")) { await new Promise((r) => { releaseA = r; }); return jsonRes(200, { ok: true, engine: "fw" }); }
    return jsonRes(503, { error: "x" });
  };
  const h = coreHarness(fetchImpl);
  h.input.value = "http://a.test:7842";
  const first = h.verify("customCoreEndpoint");
  await flush();
  h.input.value = "http://b.test:7842";
  await h.verify("customCoreEndpoint");
  assert.equal(h.state.coreConfig.verified, false);
  releaseA();
  await first;
  assert.equal(h.state.coreConfig.endpoint, "http://b.test:7842");
  assert.equal(h.state.coreConfig.verified, false, "stale endpoint A must not verify endpoint B");
  assert.match(h.state.coreConfig.note, /HTTP 503/);
  assert.match(h.toasts.at(-1), /HTTP 503/);
});

test("license import controls exist in the real HTML and are wired to the daemon import", async () => {
  const idCount = (id) => (html.match(new RegExp('\\bid="' + id + '"', "g")) || []).length;
  for (const id of ["settingsLicenseInput", "settingsLicenseBtn", "settingsLicenseTag", "honorKeyInput", "honorUnlockBtn"]) assert.equal(idCount(id), 1, "missing real element #" + id);
  assert.match(html, /<input[^>]*id="settingsLicenseInput"[^>]*>/);
  assert.match(html, /<button[^>]*id="settingsLicenseBtn"[^>]*>/);
  const wiring = between('if ($("settingsLicenseBtn")) $("settingsLicenseBtn").addEventListener("click", () => {', "});\n", html.indexOf('if ($("settingsLicenseBtn"))'));
  // Run the real wiring against elements that exist only because the HTML declares them.
  const calls = [];
  const els = { settingsLicenseInput: { value: "signed-license" }, settingsLicenseBtn: { addEventListener: (_e, fn) => { els.click = fn; } } };
  vm.runInNewContext(wiring + "});", { $: (id) => els[id] || null, unlockLicense: (v) => calls.push(v) });
  els.click();
  assert.deepEqual(calls, ["signed-license"]);
});
