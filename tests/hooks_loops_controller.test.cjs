const test = require("node:test");
const assert = require("node:assert/strict");
const path = require("node:path");

const mod = require(path.join(__dirname, "../web/assets/hooks_loops_controller.js"));
const { V1_ROUTES } = require(path.join(__dirname, "../web/assets/generated/v1-routes.js"));
const HOOK_TOGGLE_ROUTE = V1_ROUTES.postHookModulesToggle;
const GUARD_KEYS = ["guard_protected_branches", "guard_paths", "guard_commands", "prompt_cache_guard", "surgical_read_guard", "write_security_scan"];
const CALIBRATION_PROMPT = "Calibrate Auto Mode using read-only local evidence.";

function catalogEntry(id, over) {
  return Object.assign({
    id, category: "improvement", name: id, description: "", enabled: false, default_enabled: false,
    opted_in: false, effective_active: false, inactive_reason: "disabled", cadence: "0 */6 * * *",
    default_cadence: "0 */6 * * *", provider: "auto", default_provider: "auto",
    prompt: "Canonical daemon prompt for " + id, has_override: false, updated_at_ms: 0,
  }, over);
}

// In-memory daemon double covering every route the controller calls.
function createServer(opts) {
  const o = Object.assign({ schedulerExecutes: true }, opts);
  const s = {
    calls: [], failNext: new Map(), seq: 0,
    toggles: Object.fromEntries(GUARD_KEYS.map(k => [k, false])),
    timers: new Map(), schedules: new Map(),
    loops: new Map([
      ["design_cohesiveness_auditor", catalogEntry("design_cohesiveness_auditor")],
      // default_enabled but never explicitly opted in: must render OFF.
      ["ui_design_guide", catalogEntry("ui_design_guide", { enabled: true, default_enabled: true, inactive_reason: "not_opted_in" })],
      ["model-capability-calibration", catalogEntry("model-capability-calibration", { category: "autopilot", cadence: "0 4 */3 * *", prompt: CALIBRATION_PROMPT })],
    ]),
  };
  const hooksReport = () => ({ available: true, enabled: true, total_count: GUARD_KEYS.length,
    modules: GUARD_KEYS.map(k => ({ key: k, label: k, desc: "", enabled: s.toggles[k] })) });
  const json = (status, body) => ({ ok: status >= 200 && status < 300, status, json: async () => body });
  const route = (method, url, body) => {
    const [p] = url.split("?");
    if (p === HOOK_TOGGLE_ROUTE && method === "POST") {
      if (!GUARD_KEYS.includes(body.hook)) return json(400, { error: "invalid_hook" });
      s.toggles[body.hook] = body.enabled;
      return json(200, { ok: true, hook: body.hook, enabled: body.enabled, hooks: hooksReport() });
    }
    if (p === "/v1/hook-timers" && method === "GET") return json(200, { hook_timers: [...s.timers.values()] });
    if (p === "/v1/hook-timers" && method === "POST") {
      const rec = Object.assign({ id: "ht-" + (++s.seq), status: "active", run_count: 0 }, body);
      s.timers.set(rec.id, rec);
      return json(201, { hook_timer: rec });
    }
    let m = /^\/v1\/hook-timers\/([^/]+)(\/run)?$/.exec(p);
    if (m) {
      const rec = s.timers.get(decodeURIComponent(m[1]));
      if (!rec) return json(404, { error: "not_found" });
      if (m[2]) { rec.run_count++; return json(202, { hook_timer: rec }); }
      if (method === "PATCH") { Object.assign(rec, body); return json(200, { hook_timer: rec }); }
      if (method === "DELETE") { s.timers.delete(rec.id); return json(200, { hook_timer: rec }); }
    }
    if (p === "/v1/loops/catalog") return json(200, { loops: [...s.loops.values()].map(e => ({ ...e })) });
    if (p === "/v1/loops/toggle") {
      const e = s.loops.get(body.id);
      if (!e) return json(400, { error: "unknown_loop_id" });
      if (body.enabled !== undefined) { e.enabled = body.enabled; e.opted_in = body.enabled; }
      for (const k of ["name", "prompt", "cadence", "provider"]) if (body[k] !== undefined) e[k] = body[k];
      e.effective_active = e.enabled && e.opted_in && o.schedulerExecutes;
      e.inactive_reason = e.effective_active ? undefined : !e.enabled ? "disabled" : !o.schedulerExecutes ? "scheduler_record_only" : "not_opted_in";
      return json(200, { ok: true, loop: { ...e } });
    }
    if (p === "/v1/schedules" && method === "GET") return json(200, { schedules: [...s.schedules.values()] });
    if (p === "/v1/schedules" && method === "POST") {
      const rec = Object.assign({ id: "sched-" + (++s.seq), runs: 0 }, body, { status: body.status || "active" });
      s.schedules.set(rec.id, rec);
      return json(201, { schedule: rec });
    }
    m = /^\/v1\/schedules\/([^/]+)(\/run)?$/.exec(p);
    if (m) {
      const rec = s.schedules.get(decodeURIComponent(m[1]));
      if (!rec) return json(404, { error: "not_found" });
      if (m[2]) { rec.runs++; return json(202, { schedule: rec }); }
      if (method === "PATCH") { Object.assign(rec, body); return json(200, { schedule: rec }); }
      if (method === "DELETE") { s.schedules.delete(rec.id); return json(200, { schedule: rec }); }
    }
    return json(404, { error: "no_route" });
  };
  s.fetch = async (url, init) => {
    const body = init && init.body ? JSON.parse(init.body) : undefined;
    s.calls.push({ method: init.method, url, body });
    const key = init.method + " " + url.split("?")[0];
    if (s.failNext.has(key)) {
      const st = s.failNext.get(key);
      s.failNext.delete(key);
      if (st === 0) throw new Error("offline");
      return json(st, { error: { code: "store_unavailable", message: "try later" } });
    }
    return route(init.method, url, body);
  };
  return s;
}

function fakeDoc() {
  const make = tag => {
    const attrs = new Map(), listeners = {}, children = [];
    return { tagName: tag.toUpperCase(), children, textContent: "", className: "",
      setAttribute(k, v) { attrs.set(k, String(v)); }, getAttribute(k) { return attrs.has(k) ? attrs.get(k) : null; },
      append(...n) { children.push(...n); }, replaceChildren(...n) { children.length = 0; children.push(...n); },
      addEventListener(t, fn) { (listeners[t] = listeners[t] || []).push(fn); },
      click() { (listeners.click || []).forEach(fn => fn()); } };
  };
  return { createElement: make, host: make("div") };
}
const find = (node, pred, out = []) => { if (pred(node)) out.push(node); (node.children || []).forEach(c => find(c, pred, out)); return out; };

// ---------- 16 hook modes ----------
test("resolveHookModes renders all 16 modes instead of the 3-guard filter", () => {
  const rows = mod.resolveHookModes({ available: true, modules: GUARD_KEYS.map(k => ({ key: k, enabled: k === "guard_paths" })) });
  assert.equal(mod.HOOK_MODES.length, 16);
  assert.deepEqual(rows.map(r => r.key), mod.HOOK_MODES.map(m => m.key));
  const editable = rows.filter(r => r.editable).map(r => r.key);
  assert.deepEqual(editable, GUARD_KEYS);
  assert.equal(rows.find(r => r.key === "guard_paths").enabled, true);
  assert.equal(rows.find(r => r.key === "guard_commands").enabled, false);
  for (const r of rows.filter(r => !GUARD_KEYS.includes(r.key))) {
    assert.equal(r.enabled, null, r.key + " unknown must stay null, never false");
    assert.equal(r.editable, false);
    assert.ok([mod.CAP_SELF_OPT_IN, mod.CAP_CLIENT_INSTALL].includes(r.capability));
    assert.equal(r.note, mod.CAPABILITY_NOTES[r.capability]);
  }
  assert.deepEqual(rows.filter(r => r.capability === mod.CAP_SELF_OPT_IN).map(r => r.key), ["handoff_snapshot", "child_checkpoint", "lesson_prompt_inject", "polymath_research", "post_build_hygiene"]);
  assert.equal(rows.find(r => r.key === "handoff_snapshot").event, "Stop, PreCompact, PostToolUse, SessionStart");
  assert.equal(rows.filter(r => r.capability === mod.CAP_CLIENT_INSTALL).length, 5);
});

test("server capability fields override the static table and extra modules are kept", () => {
  const rows = mod.resolveHookModes({ available: true, modules: [
    { key: "handoff_snapshot", capability: mod.CAP_DAEMON_TOGGLE, editable: true, enabled: true, event: "Stop" },
    { key: "guard_paths", editable: false, enabled: true },
    { key: "future_guard", label: "Future Guard", editable: true, enabled: false },
  ] });
  assert.equal(rows.find(r => r.key === "handoff_snapshot").editable, true);
  assert.equal(rows.find(r => r.key === "guard_paths").editable, false);
  assert.equal(rows.length, mod.HOOK_MODES.length + 1);
  assert.equal(rows.at(-1).label, "Future Guard");
});

test("unavailable hook report leaves every mode read-only and unknown", () => {
  for (const report of [null, { available: false }, { available: true }]) {
    const rows = mod.resolveHookModes(report);
    assert.equal(rows.length, 16);
    assert.ok(rows.every(r => !r.editable && r.enabled === null));
  }
});

test("setHookMode toggles each daemon guard and refuses the other modes without a request", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  c.loadHookModes({ available: true, modules: GUARD_KEYS.map(k => ({ key: k, enabled: false })) });
  for (const key of GUARD_KEYS) {
    const res = await c.setHookMode(key, true);
    assert.equal(res.ok, true, key);
    assert.equal(c.state.hookRows.find(r => r.key === key).enabled, true);
    assert.deepEqual(srv.calls.at(-1).body, { hook: key, enabled: true });
  }
  const before = srv.calls.length;
  for (const mode of mod.HOOK_MODES.filter(m => !GUARD_KEYS.includes(m.key))) {
    assert.equal((await c.setHookMode(mode.key, true)).error, "hook_mode_not_editable");
  }
  assert.equal((await c.setHookMode("nope", true)).error, "unknown_hook_mode");
  assert.equal(srv.calls.length, before);
  assert.equal(c.state.hookRows.length, 16, "server reply re-resolves all 16 modes");
});

test("failed hook mode write rolls back the optimistic switch", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  c.loadHookModes({ available: true, modules: [{ key: "guard_commands", enabled: false }] });
  srv.failNext.set("POST " + HOOK_TOGGLE_ROUTE, 503);
  const res = await c.setHookMode("guard_commands", true);
  assert.equal(res.ok, false);
  assert.equal(res.error, "store_unavailable: try later");
  assert.equal(c.state.hookRows.find(r => r.key === "guard_commands").enabled, false);
  srv.failNext.set("POST " + HOOK_TOGGLE_ROUTE, 0);
  assert.equal((await c.setHookMode("guard_commands", true)).error, "offline");
  assert.equal(c.state.hookRows.find(r => r.key === "guard_commands").enabled, false);
});

test("renderHookModes draws switches for togglable modes and states for the rest", () => {
  const doc = fakeDoc();
  const toggled = [];
  const rows = mod.resolveHookModes({ available: true, modules: GUARD_KEYS.map(k => ({ key: k, enabled: true })) });
  mod.renderHookModes(doc, doc.host, rows, (k, v) => toggled.push([k, v]));
  assert.equal(doc.host.children.length, 16);
  const switches = find(doc.host, n => n.getAttribute("role") === "switch");
  assert.equal(switches.length, 6);
  assert.ok(switches.every(sw => sw.getAttribute("aria-checked") === "true"));
  switches[0].click();
  assert.deepEqual(toggled, [["guard_protected_branches", false]]);
  const states = find(doc.host, n => n.className === "fw-hook-mode-state");
  assert.equal(states.length, mod.HOOK_MODES.length - GUARD_KEYS.length);
  assert.ok(states.every(n => n.textContent === "Unknown"));
});

// ---------- Custom hooks CRUD ----------
test("custom hook CRUD round-trips through /v1/hook-timers", async () => {
  assert.equal(mod.customHookSchema.supportsDaemonApi, true);
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  const created = await c.createCustomHook({ name: "Pre-commit guard", command: "python", args: ["guard.py"], cadence: "5m", timeout_ms: 5000 });
  assert.equal(created.ok, true);
  const id = created.item.id;
  assert.deepEqual(srv.calls.at(-1).body.cadence, { kind: "interval", interval_secs: 300 });
  const listed = await c.listCustomHooks();
  assert.deepEqual(listed.items.map(h => h.id), [id]);
  const updated = await c.updateCustomHook(id, { name: "Renamed", cadence: "0 9 * * 1-5" });
  assert.equal(updated.item.name, "Renamed");
  assert.deepEqual(srv.timers.get(id).cadence, { kind: "cron", expression: "0 9 * * 1-5" });
  assert.equal((await c.updateCustomHook(id, { active: false })).item.status, "paused");
  assert.equal((await c.runCustomHook(id)).ok, true);
  assert.equal(srv.timers.get(id).run_count, 1);
  assert.equal((await c.deleteCustomHook(id)).ok, true);
  assert.equal(srv.timers.size, 0);
  assert.equal(c.state.customHooks.size, 0);
});

test("custom hook validation is UTF-8 byte aware and blocks the request", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  const res = await c.createCustomHook({ name: "\u{1F600}".repeat(25), command: "x", cadence: "2s" });
  assert.equal(res.error, "invalid_input");
  assert.equal(res.errors.length, 2);
  assert.match(res.errors[0], /100 bytes; the limit is 96/);
  assert.match(res.errors[1], /Interval must be 5s/);
  assert.equal(srv.calls.length, 0);
});

test("failed custom hook writes roll back status and deletions", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  const { item } = await c.createCustomHook({ name: "Hook", command: "x", cadence: "1h" });
  srv.failNext.set("PATCH /v1/hook-timers/" + item.id, 500);
  assert.equal((await c.updateCustomHook(item.id, { active: false })).ok, false);
  assert.equal(c.state.customHooks.get(item.id).status, "active");
  srv.failNext.set("DELETE /v1/hook-timers/" + item.id, 503);
  assert.equal((await c.deleteCustomHook(item.id)).ok, false);
  assert.ok(c.state.customHooks.has(item.id));
});

// ---------- Curated loops: explicit enrollment ----------
test("switches follow opted_in, never enabled/default_enabled or stale local overrides", async () => {
  const srv = createServer();
  const staleStorage = { fw_loop_overrides_v1: JSON.stringify({ overrides: { ui_design_guide: { enabled: true } } }) };
  const c = mod.createController({ fetch: srv.fetch, storage: staleStorage });
  await c.loadCatalog();
  const ui = c.switchState(c.state.loops.get("ui_design_guide"));
  assert.deepEqual(ui, { checked: false, active: false, status: "inactive", reason: "not_opted_in" });
  const res = await c.setLoopEnrollment("ui_design_guide", true);
  assert.equal(res.ok, true);
  assert.deepEqual(c.switchState(c.state.loops.get("ui_design_guide")), { checked: true, active: true, status: "running", reason: null });
  assert.deepEqual(srv.calls.at(-1).body, { id: "ui_design_guide", enabled: true });
});

test("opted-in loop on a record-only scheduler shows ON but not running", async () => {
  const srv = createServer({ schedulerExecutes: false });
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadCatalog();
  await c.setLoopEnrollment("design_cohesiveness_auditor", true);
  assert.deepEqual(c.switchState(c.state.loops.get("design_cohesiveness_auditor")),
    { checked: true, active: false, status: "inactive", reason: "scheduler_record_only" });
});

test("failed enrollment write restores the exact server record", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadCatalog();
  const before = { ...c.state.loops.get("design_cohesiveness_auditor") };
  srv.failNext.set("POST /v1/loops/toggle", 503);
  const res = await c.setLoopEnrollment("design_cohesiveness_auditor", true);
  assert.equal(res.ok, false);
  assert.deepEqual(c.state.loops.get("design_cohesiveness_auditor"), before);
  srv.failNext.set("POST /v1/loops/toggle", 0);
  assert.equal((await c.setLoopEnrollment("design_cohesiveness_auditor", true)).error, "offline");
  assert.deepEqual(c.state.loops.get("design_cohesiveness_auditor"), before);
  assert.equal((await c.setLoopEnrollment("missing", true)).error, "unknown_loop_id");
});

test("a 200 reply without a loop record is treated as a failed write", async () => {
  const srv = createServer();
  const base = srv.fetch;
  const c = mod.createController({ fetch: async (u, i) => (u === "/v1/loops/toggle" ? { ok: true, status: 200, json: async () => ({ ok: true }) } : base(u, i)) });
  await c.loadCatalog();
  const res = await c.setLoopEnrollment("ui_design_guide", true);
  assert.equal(res.error, "missing_loop_record");
  assert.equal(c.state.loops.get("ui_design_guide").opted_in, false);
});

test("saveLoopEdits validates cadence and UTF-8 byte limits and sends only changes", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadCatalog();
  const id = "design_cohesiveness_auditor";
  const bad = await c.saveLoopEdits(id, { cadence: "30s", prompt: "€".repeat(2731), name: "  ", provider: "Bad Provider" });
  assert.equal(bad.error, "invalid_input");
  assert.equal(bad.errors.length, 4);
  assert.ok(bad.errors.some(e => /8193 bytes; the limit is 8192/.test(e)));
  for (const cadence of ["0 25 * * *", "* * * *", "61m ", "1x", "x".repeat(65), "0 */0 * * *"]) {
    assert.equal(mod.parseCadence(cadence).ok, false, cadence);
  }
  assert.equal(srv.calls.filter(x => x.method === "POST").length, 0);
  const ok = await c.saveLoopEdits(id, { prompt: "a".repeat(mod.MAX_LOOP_PROMPT_BYTES), cadence: "2h", name: id });
  assert.equal(ok.ok, true);
  assert.deepEqual(Object.keys(srv.calls.at(-1).body).sort(), ["cadence", "id", "prompt"]);
  assert.equal(c.state.loops.get(id).cadence, "2h");
  assert.equal((await c.saveLoopEdits(id, { cadence: "2h" })).unchanged, true);
});

test("editor prompt comes from the canonical daemon catalog", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadCatalog();
  assert.equal(c.state.loops.get("model-capability-calibration").prompt, CALIBRATION_PROMPT);
});

// ---------- Run Now ----------
test("catalog Run Now uses one paused single-run schedule and never a recurring duplicate", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadCatalog();
  await c.loadSchedules();
  const first = await c.runLoopNow("model-capability-calibration");
  assert.equal(first.ok, true);
  const rec = srv.schedules.get(first.scheduleId);
  assert.equal(rec.status, "paused");
  assert.equal(rec.max_iterations, mod.ONE_SHOT_RUNS);
  assert.equal(rec.category, "model_calibration");
  assert.equal(rec.prompt, CALIBRATION_PROMPT);
  assert.deepEqual(rec.cadence, { kind: "cron", expression: "0 4 */3 * *" });
  assert.equal(rec.runs, 1);
  const second = await c.runLoopNow("model-capability-calibration");
  assert.equal(rec.auto_retire, true);
  assert.notEqual(second.scheduleId, first.scheduleId, "a queued run consumes its one iteration");
  assert.equal(rec.runs, 1);
  assert.equal(srv.schedules.get(second.scheduleId).runs, 1);
  assert.equal(srv.calls.filter(x => x.method === "POST" && x.url === "/v1/schedules").length, 2);
  assert.ok([...srv.schedules.values()].every(s => s.status !== "active"));
  assert.equal(c.state.loops.get("model-capability-calibration").schedule_id, undefined);
  assert.equal(c.state.customLoops.size, 0, "one-shot records are not custom loops");
});

test("Run Now on a custom loop triggers its own schedule without creating one", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  const { item } = await c.createCustomLoop({ name: "Nightly", prompt: "Check fleet", cadence: "1d" });
  const posts = srv.calls.filter(x => x.method === "POST" && x.url === "/v1/schedules").length;
  assert.equal((await c.runLoopNow(item.id)).ok, true);
  assert.equal(srv.schedules.get(item.id).runs, 1);
  assert.equal(srv.calls.filter(x => x.method === "POST" && x.url === "/v1/schedules").length, posts);
  assert.equal((await c.runLoopNow("missing")).error, "unknown_loop_id");
});

test("failed one-shot creation surfaces the error and runs nothing", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadCatalog();
  srv.failNext.set("POST /v1/schedules", 400);
  const res = await c.runLoopNow("design_cohesiveness_auditor");
  assert.equal(res.ok, false);
  assert.ok(!srv.calls.some(x => x.url.endsWith("/run")));
});

// ---------- Clean reload ----------
test("custom loops are rebuilt from server records after a clean reload", async () => {
  const srv = createServer();
  const a = mod.createController({ fetch: srv.fetch });
  await a.loadCatalog();
  await a.createCustomLoop({ name: "Morning check", prompt: "Summarise overnight runs", cadence: "30m", provider: "codex" });
  await a.createCustomLoop({ name: "Weekly", prompt: "Weekly digest", cadence: "0 9 * * 1", active: false });
  await a.runLoopNow("design_cohesiveness_auditor");
  await a.setLoopEnrollment("design_cohesiveness_auditor", true);

  srv.schedules.set("sched-temp", { id: "sched-temp", name: "Temporary", category: "custom", auto_retire: true });
  const b = mod.createController({ fetch: srv.fetch, storage: { fw_loop_overrides_v1: "{\"custom\":{\"ghost\":{}}}" } });
  await b.reload();
  const loops = [...b.state.customLoops.values()];
  assert.deepEqual(loops.map(l => [l.name, l.cadence, l.provider, l.active]), [
    ["Morning check", "30m", "codex", true],
    ["Weekly", "0 9 * * 1", "auto", false],
  ]);
  assert.ok(loops.every(l => l.isCustom && l.id.startsWith("sched-")));
  assert.equal(b.switchState(b.state.loops.get("design_cohesiveness_auditor")).checked, true);
});

test("custom loop pause and delete roll back when the daemon rejects them", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  const { item } = await c.createCustomLoop({ name: "Loop", prompt: "p", cadence: "1h" });
  srv.failNext.set("PATCH /v1/schedules/" + item.id, 503);
  assert.equal((await c.setCustomLoopActive(item.id, false)).ok, false);
  assert.equal(c.state.customLoops.get(item.id).active, true);
  assert.equal((await c.setCustomLoopActive(item.id, false)).item.active, false);
  srv.failNext.set("DELETE /v1/schedules/" + item.id, 500);
  assert.equal((await c.deleteCustomLoop(item.id)).ok, false);
  assert.ok(c.state.customLoops.has(item.id));
  assert.equal((await c.deleteCustomLoop(item.id)).ok, true);
  assert.equal(srv.schedules.size, 0);
  assert.equal((await c.createCustomLoop({ name: "x", prompt: "", cadence: "10s" })).errors.length, 2);
});

test("renderLoops draws switches from enrollment and wires Run Now", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadCatalog();
  await c.createCustomLoop({ name: "Custom", prompt: "p", cadence: "1h" });
  const doc = fakeDoc();
  const seen = [];
  mod.renderLoops(doc, doc.host, c, { onEnroll: (id, on) => seen.push(["enroll", id, on]), onRunNow: id => seen.push(["run", id]) });
  assert.equal(doc.host.children.length, 4);
  const switches = find(doc.host, n => n.getAttribute("role") === "switch");
  assert.deepEqual(switches.map(s => s.getAttribute("aria-checked")), ["false", "false", "false", "true"]);
  switches[1].click();
  find(doc.host, n => n.textContent === "Run now")[0].click();
  assert.deepEqual(seen, [["enroll", "ui_design_guide", true], ["run", "design_cohesiveness_auditor"]]);
});

test("cadence helpers round-trip intervals and cron", () => {
  assert.deepEqual(mod.parseCadence("90s").cadence, { kind: "interval", interval_secs: 90 });
  assert.equal(mod.parseCadence("59s").ok, false);
  assert.equal(mod.parseCadence("5s", 5).ok, true);
  assert.equal(mod.parseCadence("366d").ok, false);
  assert.equal(mod.parseCadence("*/15 0-6 1,15 * 0").ok, true);
  assert.equal(mod.cadenceToText({ kind: "interval", interval_secs: 7200 }), "2h");
  assert.equal(mod.cadenceToText({ kind: "interval", interval_secs: 90 }), "90s");
  assert.equal(mod.cadenceToText({ kind: "cron", expression: "0 4 * * *" }), "0 4 * * *");
  assert.equal(mod.cadenceToText(null), "");
  assert.equal(mod.utf8Bytes("€"), 3);
});

// ---------- Astra blind-review regressions ----------
const reply = body => ({ ok: true, status: 200, json: async () => body });
// Wraps the daemon double so one "METHOD /path" prefix answers 200 with a fixed body.
const overriding = (srv, method, prefix, body) => async (u, i) =>
  (i.method === method && u.startsWith(prefix) ? (srv.calls.push({ method, url: u }), reply(body)) : srv.fetch(u, i));

test("P1: 2xx replies without an authoritative record or state are failures that roll back", async () => {
  for (const body of [{}, null, { ok: true }]) {
    const srv = createServer();
    const hooks = mod.createController({ fetch: overriding(srv, "POST", HOOK_TOGGLE_ROUTE, body) });
    hooks.loadHookModes({ available: true, modules: [{ key: "guard_paths", enabled: false }] });
    const toggled = await hooks.setHookMode("guard_paths", true);
    assert.equal(toggled.ok, false);
    assert.equal(toggled.error, "missing_hook_state");
    assert.equal(toggled.status, 200);
    assert.equal(hooks.state.hookRows.find(r => r.key === "guard_paths").enabled, false, "optimistic flip is reverted");
  }
  const srv = createServer();
  const real = mod.createController({ fetch: srv.fetch });
  const { item: hook } = await real.createCustomHook({ name: "Hook", command: "x", cadence: "1h" });
  const { item: loop } = await real.createCustomLoop({ name: "Loop", prompt: "p", cadence: "1h" });

  const c = mod.createController({ fetch: overriding(srv, "PATCH", "/v1/", {}) });
  await c.listCustomHooks();
  await c.loadSchedules();
  const patched = await c.updateCustomHook(hook.id, { active: false });
  assert.deepEqual([patched.ok, patched.error], [false, "missing_hook_timer_record"]);
  assert.equal(c.state.customHooks.get(hook.id).status, "active");
  const paused = await c.setCustomLoopActive(loop.id, false);
  assert.deepEqual([paused.ok, paused.error], [false, "missing_schedule_record"]);
  assert.equal(c.state.customLoops.get(loop.id).active, true);

  const created = await mod.createController({ fetch: overriding(srv, "POST", "/v1/hook-timers", {}) })
    .createCustomHook({ name: "New", command: "x", cadence: "1h" });
  assert.deepEqual([created.ok, created.error], [false, "missing_hook_timer_record"]);
});

test("P1: missing or null opted_in/effective_active render as unknown, not OFF or paused", () => {
  const c = mod.createController({ fetch: async () => reply({}) });
  for (const over of [{ opted_in: undefined, effective_active: undefined }, { opted_in: null, effective_active: null }]) {
    const entry = catalogEntry("x", over);
    delete entry.inactive_reason;
    assert.deepEqual(c.switchState(entry), { checked: null, active: null, status: "unknown", reason: "unknown" });
  }
  assert.equal(c.switchState(catalogEntry("y", { opted_in: true, effective_active: null })).checked, true);
  c.state.loops.set("x", catalogEntry("x", { opted_in: null, effective_active: null }));
  c.state.customLoops.set("s1", { id: "s1", name: "Odd", cadence: "1h", active: null, status: "unknown" });
  const doc = fakeDoc();
  mod.renderLoops(doc, doc.host, c, {});
  assert.equal(find(doc.host, n => n.getAttribute("role") === "switch").length, 0);
  assert.equal(find(doc.host, n => n.textContent === "Unknown").length, 2);
  assert.equal(find(doc.host, n => /Status unknown$/.test(n.textContent)).length, 2);
});

test("P1: schedules with a missing or unrecognised status load as unknown custom loops", async () => {
  const srv = createServer();
  srv.schedules.set("s1", { id: "s1", name: "No status", prompt: "p", category: "custom", cadence: { kind: "interval", interval_secs: 3600 } });
  srv.schedules.set("s2", { id: "s2", name: "Weird", prompt: "p", category: "custom", status: "archived" });
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadSchedules();
  for (const id of ["s1", "s2"]) {
    assert.equal(c.state.customLoops.get(id).active, null, id);
    assert.equal(c.state.customLoops.get(id).status, "unknown", id);
  }
});

test("P2: an available report with an empty module list enables no guard edits", async () => {
  const rows = mod.resolveHookModes({ available: true, modules: [] });
  assert.equal(rows.length, 16);
  assert.ok(rows.every(r => !r.editable && r.enabled === null));
  assert.ok(rows.filter(r => GUARD_KEYS.includes(r.key)).every(r => r.note === "Not reported by the daemon."));
  const partial = mod.resolveHookModes({ available: true, modules: [{ key: "guard_paths", enabled: true }] });
  assert.deepEqual(partial.filter(r => r.editable).map(r => r.key), ["guard_paths"]);
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  c.loadHookModes({ available: true, modules: [] });
  assert.equal((await c.setHookMode("guard_commands", true)).error, "hook_mode_not_editable");
  assert.equal(srv.calls.length, 0);
});

test("P2: Run Now never reuses a one-shot schedule whose provider or category is stale", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadCatalog();
  await c.loadSchedules();
  const id = "design_cohesiveness_auditor";
  const first = await c.runLoopNow(id);
  assert.equal(srv.schedules.get(first.scheduleId).provider, "auto");
  c.state.loops.get(id).provider = "codex"; // catalog provider changed since the one-shot was created
  const second = await c.runLoopNow(id);
  assert.notEqual(second.scheduleId, first.scheduleId);
  assert.equal(srv.schedules.get(second.scheduleId).provider, "codex");
  assert.equal(srv.schedules.get(first.scheduleId).runs, 1, "stale record is not re-run");
  c.state.loops.get(id).category = "autopilot"; // category moved: one-shot category changes too
  const third = await c.runLoopNow(id);
  assert.notEqual(third.scheduleId, second.scheduleId);
  assert.equal(srv.schedules.get(third.scheduleId).category, "autopilot");
  await c.loadSchedules();
  assert.equal((await c.runLoopNow(id)).scheduleId, third.scheduleId, "matching unconsumed daemon record is reused");
});

test("status constants are exported and drive request bodies", async () => {
  assert.deepEqual([mod.STATUS_ACTIVE, mod.STATUS_PAUSED, mod.STATUS_UNKNOWN, mod.NO_HTTP_STATUS], ["active", "paused", "unknown", 0]);
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  await c.createCustomLoop({ name: "L", prompt: "p", cadence: "1h", active: false });
  assert.equal(srv.calls.at(-1).body.status, mod.STATUS_PAUSED);
  assert.equal((await c.setHookMode("nope", true)).status, mod.NO_HTTP_STATUS);
});

test("custom and Run Now schedules pin explicit providers only", async () => {
  const srv = createServer(), id = "design_cohesiveness_auditor";
  srv.loops.get(id).provider = "gemini";
  const c = mod.createController({ fetch: srv.fetch });
  await c.loadCatalog();
  for (const provider of ["auto", "codex"]) {
    const { item } = await c.createCustomLoop({ name: "Check", prompt: "Review", cadence: "1h", provider });
    assert.equal(srv.schedules.get(item.id).use_schedule_provider, provider !== "auto");
  }
  const first = await c.runLoopNow(id);
  const rec = srv.schedules.get(first.scheduleId);
  assert.equal(rec.use_schedule_provider, true);
  rec.use_schedule_provider = false;
  await c.loadSchedules();
  const next = await c.runLoopNow(id);
  assert.notEqual(next.scheduleId, first.scheduleId);
  assert.equal(srv.schedules.get(next.scheduleId).use_schedule_provider, true);
});

test("Run Now upgrades legacy custom providers and stops on failed upgrade", async () => {
  const srv = createServer();
  const c = mod.createController({ fetch: srv.fetch });
  const { item } = await c.createCustomLoop({ name: "Legacy", prompt: "Check fleet", cadence: "1d", provider: "gemini" });
  const rec = srv.schedules.get(item.id);
  rec.use_schedule_provider = false;
  await c.loadSchedules();
  srv.failNext.set("PATCH /v1/schedules/" + item.id, 503);
  assert.equal((await c.runLoopNow(item.id)).ok, false);
  assert.equal(rec.runs, 0);
  assert.equal((await c.runLoopNow(item.id)).ok, true);
  assert.equal(rec.use_schedule_provider, true);
  assert.equal(rec.runs, 1);
});
