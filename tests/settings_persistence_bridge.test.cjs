const assert = require("node:assert/strict");
const { test } = require("node:test");
const B = require("../web/assets/settings_persistence_bridge.js");
const R = require("../web/assets/customizability_router.js");

function memoryStorage() {
  const map = new Map();
  return { getItem: k => (map.has(k) ? map.get(k) : null), setItem: (k, v) => map.set(k, String(v)), map };
}
function memStore(key = "k", storage = memoryStorage()) {
  return Object.assign(B.createLocalStore({ storage, key }), { storage });
}
function response(status, body) {
  return { ok: status >= 200 && status < 300, status, json: async () => body };
}
function deferred() {
  let resolve;
  const promise = new Promise(r => { resolve = r; });
  return { promise, resolve };
}

test("persistVerified reports saved only after an identical read-back", async () => {
  const ok = await B.persistVerified(memStore(), { a: 1 });
  assert.deepEqual(ok, { ok: true, saved: true, value: { a: 1 } });
  const lossy = { save: async () => {}, load: async () => ({ a: 2 }) };
  const bad = await B.persistVerified(lossy, { a: 1 });
  assert.equal(bad.saved, false);
  assert.equal(bad.error, B.ERR.VERIFY);
  const throws = { save: async () => { throw new Error("quota"); }, load: async () => null };
  const w = await B.persistVerified(throws, { a: 1 });
  assert.equal(w.saved, false);
  assert.equal(w.error, B.ERR.WRITE);
});

test("experience level bridge persists, normalizes aliases and notifies presets", async () => {
  const store = memStore(B.EXPERIENCE_STORAGE_KEY);
  const bridge = B.createExperienceLevelBridge({ store });
  const seen = [];
  bridge.subscribe((level, source) => seen.push([level, source]));
  const res = await bridge.set("pro", "preset");
  assert.deepEqual(res, { ok: true, saved: true, level: "complex" });
  assert.deepEqual(seen, [["complex", "preset"]]);
  assert.equal(store.storage.getItem(B.EXPERIENCE_STORAGE_KEY), JSON.stringify({ level: "complex" }));
  const reloaded = B.createExperienceLevelBridge({ store });
  assert.equal(reloaded.get(), "default");
  assert.deepEqual(await reloaded.load(), { ok: true, level: "complex", persisted: true });
});

test("experience level bridge rejects unknown levels and keeps state on write failure", async () => {
  const bridge = B.createExperienceLevelBridge({ store: memStore() });
  const bad = await bridge.set("wizard");
  assert.equal(bad.saved, false);
  assert.equal(bad.error, B.ERR.INVALID);
  const failing = B.createExperienceLevelBridge({ store: { save: async () => { throw new Error("x"); }, load: async () => null } });
  let notified = false;
  failing.subscribe(() => { notified = true; });
  const res = await failing.set("vibe");
  assert.equal(res.saved, false);
  assert.equal(res.level, "default");
  assert.equal(failing.get(), "default");
  assert.equal(notified, false);
});

test("envelope queue serializes PUTs in order", async () => {
  const calls = [];
  const gates = [deferred(), deferred()];
  let i = 0;
  const fetch = async (url, init) => {
    calls.push(init.method + " " + (init.body || ""));
    if (init.method === "GET") return response(200, { hooks: {} });
    const gate = gates[i++];
    await gate.promise;
    return response(200, JSON.parse(init.body));
  };
  const q = B.createEnvelopeQueue({ fetch });
  await q.hydrate();
  const p1 = q.put({ hooks: { a: true } });
  const p2 = q.put({ hooks: { a: true, b: true } });
  await new Promise(r => setImmediate(r));
  assert.equal(calls.filter(c => c.startsWith("PUT")).length, 1, "second PUT waits for the first");
  assert.deepEqual(q.state(), { hooks: { a: true, b: true } }, "optimistic view shows latest");
  gates[0].resolve();
  assert.equal((await p1).saved, true);
  gates[1].resolve();
  assert.equal((await p2).saved, true);
  assert.deepEqual(calls.slice(1), ['PUT {"hooks":{"a":true}}', 'PUT {"hooks":{"a":true,"b":true}}']);
  assert.deepEqual(q.confirmed(), { hooks: { a: true, b: true } });
  assert.equal(q.pending(), 0);
});

test("envelope queue rolls back to authoritative server state on failure", async () => {
  let server = { hooks: { guard: true } };
  const fetch = async (url, init) => {
    if (init.method === "GET") return response(200, server);
    server = { hooks: { guard: true }, rev: 2 }; // another writer changed it
    return response(500, { error: "boom" });
  };
  const states = [];
  const q = B.createEnvelopeQueue({ fetch, onState: (s, meta) => states.push([s, meta.reason]) });
  await q.hydrate();
  const res = await q.put({ hooks: { guard: false } });
  assert.equal(res.saved, false);
  assert.equal(res.rolledBackTo, "authoritative");
  assert.deepEqual(res.state, { hooks: { guard: true }, rev: 2 });
  assert.deepEqual(q.state(), { hooks: { guard: true }, rev: 2 });
  assert.deepEqual(states.map(s => s[1]), ["hydrate", "optimistic", "settled"]);
});

test("envelope queue falls back to last confirmed state when the server is unreachable", async () => {
  let up = true;
  const fetch = async (url, init) => {
    if (!up) throw new Error("offline");
    return response(200, { hooks: { x: true } });
  };
  const q = B.createEnvelopeQueue({ fetch });
  await q.hydrate();
  up = false;
  const res = await q.put({ hooks: { x: false } });
  assert.equal(res.saved, false);
  assert.equal(res.rolledBackTo, "last_confirmed");
  assert.deepEqual(q.state(), { hooks: { x: true } });
  up = true;
  assert.equal((await q.put({ hooks: { x: true, y: true } })).saved, true, "queue keeps working after a failure");
});

test("license bridge starts unknown/loading, never as success", () => {
  const lic = B.createLicenseBridge({ fetch: async () => response(200, {}) });
  const s = lic.state();
  assert.equal(s.phase, B.LICENSE_PHASE.LOADING);
  assert.equal(s.status, "unknown");
  assert.equal(s.ok, false);
});

test("license refresh classifies daemon responses honestly", async () => {
  const cases = [
    [response(200, { status: "valid", valid: true, edition: "pro" }), true, "Licensed"],
    [response(200, { status: "missing", perpetual_fallback: true }), true, "Local · Unlocked"],
    [response(200, { status: "expired", valid: false }), false, "License expired"],
    [response(500, null), false, "License status unknown"]
  ];
  for (const [res, ok, label] of cases) {
    const lic = B.createLicenseBridge({ fetch: async () => res });
    const s = await lic.refresh();
    assert.equal(s.ok, ok, label);
    assert.equal(s.label, label);
  }
  const offline = B.createLicenseBridge({ fetch: async () => { throw new Error("down"); } });
  assert.equal((await offline.refresh()).ok, false);
});

test("license import is verified only after restart reload confirms it", async () => {
  let gets = 0;
  const fetch = async (url, init) => {
    if (url === B.LICENSE_IMPORT_ENDPOINT) return response(200, { status: "valid", valid: true });
    gets += 1;
    if (gets < 3) throw new Error("restarting");
    return response(200, { status: "valid", valid: true, edition: "pro" });
  };
  const slept = [];
  const lic = B.createLicenseBridge({ fetch, sleep: async ms => slept.push(ms), verifyDelayMs: 7 });
  const res = await lic.importLicense("  signed  ");
  assert.equal(res.verified, true);
  assert.equal(res.state.label, "Licensed");
  assert.deepEqual(slept, [7, 7]);
});

test("license import fails honestly when reload never confirms or import is rejected", async () => {
  const neverConfirms = async url => url === B.LICENSE_IMPORT_ENDPOINT
    ? response(200, { status: "valid", valid: true })
    : response(200, { status: "missing" });
  const lic = B.createLicenseBridge({ fetch: neverConfirms, sleep: async () => {}, verifyAttempts: 2 });
  const res = await lic.importLicense("x");
  assert.equal(res.verified, false);
  assert.equal(res.saved, false);
  assert.equal(lic.state().ok, false);
  const rejected = B.createLicenseBridge({ fetch: async () => response(400, { error: { code: "bad_signature" } }) });
  const r2 = await rejected.importLicense("x");
  assert.equal(r2.verified, false);
  assert.equal(r2.detail, "bad_signature");
  assert.equal((await rejected.importLicense("   ")).error, B.ERR.INVALID);
});

test("quick connect persists toggles and refuses secret-bearing fields", async () => {
  const store = memStore(B.QUICK_CONNECT_STORAGE_KEY);
  const qc = B.createQuickConnectStore({ store });
  assert.equal((await qc.setProvider("claude", { enabled: false })).saved, true);
  assert.equal((await qc.setProvider("codex", { authMode: "api_key_env", envVar: "OPENAI_API_KEY" })).saved, true);
  assert.deepEqual(await qc.load(), { claude: { enabled: false }, codex: { authMode: "api_key_env", envVar: "OPENAI_API_KEY" } });
  assert.equal((await qc.setProvider("codex", { apiKey: "sk-123" })).saved, false);
  assert.equal((await qc.setProvider("codex", { envVar: "sk-live-abc" })).saved, false);
  assert.equal((await qc.setProvider("Bad Id!", { enabled: true })).saved, false);
  assert.ok(!store.storage.getItem(B.QUICK_CONNECT_STORAGE_KEY).includes("sk-"));
});

test("custom core store validates and verifies persistence", async () => {
  const store = memStore(B.CUSTOM_CORE_STORAGE_KEY);
  const core = B.createCustomCoreStore({ store });
  assert.deepEqual(await core.load(), { mode: "bundled" });
  const res = await core.save({ mode: "custom", endpoint: "http://127.0.0.1:7777/" });
  assert.equal(res.saved, true);
  assert.deepEqual(await core.load(), { mode: "custom", endpoint: "http://127.0.0.1:7777" });
  for (const bad of [{ mode: "custom" }, { mode: "custom", endpoint: "file:///etc/passwd" },
    { mode: "custom", endpoint: "http://user:pw@host" }, { mode: "remote" }]) {
    assert.equal((await core.save(bad)).saved, false, JSON.stringify(bad));
  }
  assert.deepEqual(await core.load(), { mode: "custom", endpoint: "http://127.0.0.1:7777" }, "rejected saves leave state");
});

test("http store sends GET/PUT JSON and surfaces HTTP errors", async () => {
  const seen = [];
  const store = B.createHttpStore({ url: "/x", fetch: async (url, init) => {
    seen.push(init.method);
    return init.method === "PUT" ? response(503, null) : response(200, { v: 1 });
  } });
  assert.deepEqual(await store.load(), { v: 1 });
  await assert.rejects(store.save({ v: 2 }), /http_error 503/);
  assert.deepEqual(seen, ["GET", "PUT"]);
});

function routerWithBridges() {
  const experience = B.createExperienceLevelBridge({ store: memStore() });
  const core = B.createCustomCoreStore({ store: memStore() });
  const quickConnect = B.createQuickConnectStore({ store: memStore() });
  const router = R.createCustomizabilityRouter({ handlers: R.bridgeHandlers({ experience, core, quickConnect }) });
  return { router, experience, core, quickConnect };
}

test("router persists recognized commands through bridges", async () => {
  const { router, experience, core, quickConnect } = routerWithBridges();
  const res = await router.route("Set experience to Engineer + use custom core at http://127.0.0.1:9000/Api + disable gemini");
  assert.equal(res.status, R.STATUS.SAVED);
  assert.equal(res.savedCount, 3);
  assert.equal(experience.get(), "engineer");
  assert.deepEqual(await core.load(), { mode: "custom", endpoint: "http://127.0.0.1:9000/Api" });
  assert.deepEqual(await quickConnect.load(), { gemini: { enabled: false } });
});

test("router explicitly rejects unknown commands and never claims saved", async () => {
  const { router } = routerWithBridges();
  const res = await router.route("make it sparkle");
  assert.equal(res.saved, false);
  assert.equal(res.status, R.STATUS.REJECTED);
  assert.equal(res.results[0].reason, R.REASON.UNKNOWN);
  assert.match(R.describe(res), /Not recognized \(nothing saved\)/);
  const mixed = await router.route("vibe mode + make it sparkle");
  assert.equal(mixed.status, R.STATUS.PARTIAL);
  assert.equal(mixed.saved, false);
  assert.deepEqual(mixed.results.map(r => r.saved), [true, false]);
  assert.equal((await router.route("   ")).status, R.STATUS.EMPTY);
});

test("router rejects recognized commands without a persistent handler", async () => {
  const router = R.createCustomizabilityRouter({ handlers: {} });
  const res = await router.route("envelope guard_paths off");
  assert.equal(res.saved, false);
  assert.equal(res.results[0].reason, R.REASON.NO_HANDLER);
  assert.throws(() => router.register("made.up", () => {}), /unknown_command/);
});

test("router reports failure when a handler does not actually save or throws", async () => {
  const router = R.createCustomizabilityRouter({ handlers: {
    [R.COMMAND_IDS.EXPERIENCE]: async () => ({ ok: true }),
    [R.COMMAND_IDS.CORE_BUNDLED]: async () => { throw new Error("disk full"); }
  } });
  const a = await router.route("experience vibe");
  assert.equal(a.saved, false);
  assert.equal(a.results[0].reason, R.REASON.NOT_SAVED);
  const b = await router.route("use bundled core");
  assert.equal(b.status, R.STATUS.FAILED);
  assert.equal(b.results[0].detail, "disk full");
});

test("router envelope handler goes through the serialized queue and needs hydration", async () => {
  let server = { hooks: { guard_paths: true } };
  const fetch = async (url, init) => {
    if (init.method === "PUT") server = JSON.parse(init.body);
    return response(200, server);
  };
  const envelope = B.createEnvelopeQueue({ fetch });
  const router = R.createCustomizabilityRouter({ handlers: R.bridgeHandlers({ envelope }) });
  const early = await router.route("envelope guard_paths off");
  assert.equal(early.saved, false, "no claim before authoritative state is loaded");
  await envelope.hydrate();
  const res = await router.route("pro envelope guard_paths off");
  assert.equal(res.saved, true);
  assert.deepEqual(server, { hooks: { guard_paths: false } });
});

test("router enforces command limits", async () => {
  const { router } = routerWithBridges();
  const many = Array.from({ length: 9 }, () => "vibe mode").join(" + ");
  assert.equal((await router.route(many)).reason, R.REASON.TOO_MANY);
  const long = await router.route("use custom core at http://h/" + "a".repeat(300));
  assert.equal(long.results[0].reason, R.REASON.TOO_LONG);
});
