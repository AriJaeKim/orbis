/* FW Web Hooks & Curated Loops controller.
   - Hook modes and custom hooks backed by the daemon's /v1/hook-timers store.
   - Curated loops: switches follow server enrollment (opted_in / effective_active) only, canonical
     daemon prompts, cadence + UTF-8 byte validation, one-shot Run Now, and custom loops rebuilt from /v1/schedules records (no local overrides).
   DOM output uses createElement/textContent only. */
(function () {
  "use strict";
  const domHelpers = typeof require === "function" ? require("./dom_helpers.js") : null;

  // Daemon routes from generated V1_ROUTES (explicit dynamic import in browser, CJS require in Node tests).
  let cachedV1Routes = (typeof globalThis !== "undefined" && globalThis.V1_ROUTES) || null;
  if (!cachedV1Routes && typeof require === "function") {
    try { cachedV1Routes = require("./generated/v1-routes.js").V1_ROUTES; } catch (_) {}
  }
  async function getV1Routes() {
    if (cachedV1Routes) return cachedV1Routes;
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    return (cachedV1Routes = V1_ROUTES);
  }
  const routeFor = async (key, fallback) => (await getV1Routes())[key] || fallback;
  const V1_ROOT = "/v1";
  const HOOK_TOGGLE_PATH = (cachedV1Routes && cachedV1Routes.postHookModulesToggle) || (V1_ROOT + "/hook-modules/toggle");
  const HOOK_TIMERS_PATH = (cachedV1Routes && cachedV1Routes.getHookTimers) || (V1_ROOT + "/hook-timers");
  const LOOPS_CATALOG_PATH = (cachedV1Routes && cachedV1Routes.getLoopsCatalog) || (V1_ROOT + "/loops/catalog");
  const LOOPS_TOGGLE_PATH = (cachedV1Routes && cachedV1Routes.postLoopsToggle) || (V1_ROOT + "/loops/toggle");
  const SCHEDULES_PATH = (cachedV1Routes && cachedV1Routes.getSchedules) || (V1_ROOT + "/schedules");
  const RUN_SUFFIX = "/run";

  // Limits mirrored from fw-daemon (modular_choices.rs, schedules.rs, hook_timers.rs).
  const MAX_LOOP_NAME_BYTES = 96;
  const MAX_LOOP_PROMPT_BYTES = 8 * 1024;
  const MAX_CADENCE_BYTES = 64;
  const SECONDS_PER_UNIT = { s: 1, m: 60, h: 3600, d: 86400 };
  const MIN_SCHEDULE_INTERVAL_SECS = 60;
  const MAX_INTERVAL_SECS = 365 * 24 * 3600;
  const MAX_HOOK_NAME_BYTES = 96;
  const MAX_HOOK_DESCRIPTION_BYTES = 256;
  const MAX_HOOK_COMMAND_BYTES = 1024;
  const MAX_HOOK_ARGS = 64;
  const MIN_HOOK_INTERVAL_SECS = 5;
  const MIN_HOOK_TIMEOUT_MS = 100;
  const MAX_HOOK_TIMEOUT_MS = 15 * 60 * 1000;
  const CRON_FIELD_COUNT = 5;
  const CRON_BOUNDS = [[0, 59], [0, 23], [1, 31], [1, 12], [0, 7]];
  const PROVIDER_RE = /^[a-z0-9_-]{1,32}$/;
  const DEFAULT_PROVIDER = "auto";
  const scheduleProvider = provider => ({ provider, use_schedule_provider: provider !== DEFAULT_PROVIDER });
  const ONE_SHOT_RUNS = 1;
  const RUN_NOW_NAME_PREFIX = "[run-now] ";
  const CUSTOM_CATEGORY = "custom";
  const CALIBRATION_LOOP_ID = "model-capability-calibration";
  // Record status values (schedules + hook timers) and the switch state for unknown server data.
  const STATUS_ACTIVE = "active";
  const STATUS_PAUSED = "paused";
  const STATUS_RUNNING = "running";
  const STATUS_INACTIVE = "inactive";
  const STATUS_UNKNOWN = "unknown";
  const NO_HTTP_STATUS = 0; // network failure or a client-side refusal before any request
  const statusFor = on => (on ? STATUS_ACTIVE : STATUS_PAUSED);
  const boolOrNull = v => (typeof v === "boolean" ? v : null); // null = unknown, never false

  const CAP_DAEMON_TOGGLE = "daemon_toggle"; // switch writes the daemon guard overlay
  const CAP_SELF_OPT_IN = "self_opt_in";     // module reads its own opt-in settings
  const CAP_CLIENT_INSTALL = "client_install"; // registered in a client hook config by the CLI
  const CAPABILITY_NOTES = {
    [CAP_DAEMON_TOGGLE]: "Switch saves to the daemon guard overlay.",
    [CAP_SELF_OPT_IN]: "Uses its own opt-in setting, not a guard switch.",
    [CAP_CLIENT_INSTALL]: "Installed per client with `fleet-watch hooks install`.",
  };
  const HOOK_MODES = Object.freeze([
    { key: "guard_protected_branches", label: "Protected Branch Guard", event: "PreToolUse", capability: CAP_DAEMON_TOGGLE },
    { key: "guard_paths", label: "Path Guard", event: "PreToolUse", capability: CAP_DAEMON_TOGGLE },
    { key: "guard_commands", label: "Command Guard", event: "PreToolUse", capability: CAP_DAEMON_TOGGLE },
    { key: "prompt_cache_guard", label: "Prompt Cache Guard", event: "PreToolUse", capability: CAP_DAEMON_TOGGLE },
    { key: "surgical_read_guard", label: "Surgical Read Guard", event: "PreToolUse", capability: CAP_DAEMON_TOGGLE },
    { key: "write_security_scan", label: "Write Security Scan", event: "PreToolUse", capability: CAP_DAEMON_TOGGLE },
    { key: "handoff_snapshot", label: "Handoff Snapshot", event: "Stop, PreCompact, PostToolUse, SessionStart", capability: CAP_SELF_OPT_IN },
    { key: "child_checkpoint", label: "Child Checkpoint", event: "SessionStart, UserPromptSubmit, PostToolUse", capability: CAP_SELF_OPT_IN },
    { key: "lesson_prompt_inject", label: "Lesson Prompt Inject", event: "UserPromptSubmit", capability: CAP_SELF_OPT_IN },
    { key: "polymath_research", label: "Polymath Research", event: "UserPromptSubmit", capability: CAP_SELF_OPT_IN },
    { key: "post_build_hygiene", label: "Post-build cleanup", event: "PostToolUse", capability: CAP_SELF_OPT_IN },
    { key: "usage_hook", label: "Usage Hook", event: "UserPromptSubmit", capability: CAP_CLIENT_INSTALL },
    { key: "rag_inject", label: "RAG Inject", event: "UserPromptSubmit", capability: CAP_CLIENT_INSTALL },
    { key: "dispatch_gate_hook", label: "Dispatch Gate", event: "PreToolUse", capability: CAP_CLIENT_INSTALL },
    { key: "auto_refill", label: "Auto Refill", event: "PreToolUse", capability: CAP_CLIENT_INSTALL },
    { key: "usage_statusline", label: "Usage Status Line", event: "statusLine", capability: CAP_CLIENT_INSTALL },
  ]);

  const utf8Bytes = text => new TextEncoder().encode(String(text)).length;
  const fail = (error, status) => ({ ok: false, status: status || NO_HTTP_STATUS, error, data: null });
  const isObj = v => v !== null && typeof v === "object" && !Array.isArray(v);

  function errText(data, status) {
    const err = isObj(data) ? data.error : null;
    if (typeof err === "string") return err;
    if (isObj(err)) return [err.code, err.message].filter(Boolean).join(": ") || "HTTP " + status;
    return "HTTP " + status;
  }

  async function apiJson(fetchFn, method, url, body) {
    const opts = { method, credentials: "same-origin", redirect: "error", cache: "no-store" };
    if (body !== undefined) Object.assign(opts, { headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) });
    // Hook timer writes are bearer-only, so they go through the connected private bearer.
    const send = (method !== "GET" && url.startsWith(V1_ROOT + "/hook-timers") && globalThis.fwPrivateFetch) || fetchFn;
    let res, data = null;
    try { res = await send(url, opts); } catch (err) { return fail((err && err.message) || "network_error"); }
    try { data = await res.json(); } catch (_) { data = null; }
    return res.ok ? { ok: true, status: res.status, error: null, data } : { ok: false, status: res.status, error: errText(data, res.status), data };
  }

  // ---------- Validation ----------
  function checkText(value, field, maxBytes) {
    const text = String(value ?? "");
    if (!text.trim()) return field + " is required";
    if (text.includes("\0")) return field + " contains a NUL character";
    const bytes = utf8Bytes(text);
    return bytes > maxBytes ? field + " is " + bytes + " bytes; the limit is " + maxBytes + " UTF-8 bytes" : null;
  }

  function cronPartOk(part, [lo, hi]) {
    const m = /^(\*|\d+(?:-\d+)?)(?:\/(\d+))?$/.exec(part);
    if (!m || (m[2] !== undefined && Number(m[2]) < 1)) return false;
    if (m[1] === "*") return true;
    const [a, b = a] = m[1].split("-").map(Number);
    return a >= lo && b <= hi && a <= b;
  }

  // Parse `<n><s|m|h|d>` or 5-field UTC cron into a daemon cadence object.
  function parseCadence(raw, minIntervalSecs) {
    const text = String(raw ?? "");
    if (!text || utf8Bytes(text) > MAX_CADENCE_BYTES || text !== text.trim() || /[^\x21-\x7e ]/.test(text)) {
      return { ok: false, error: "Cadence must be 1-" + MAX_CADENCE_BYTES + " printable ASCII bytes" };
    }
    const short = /^(\d+)([smhd])$/.exec(text);
    if (short) {
      const secs = Number(short[1]) * SECONDS_PER_UNIT[short[2]];
      const min = minIntervalSecs || MIN_SCHEDULE_INTERVAL_SECS;
      if (secs < min || secs > MAX_INTERVAL_SECS) return { ok: false, error: "Interval must be " + min + "s to 365d" };
      return { ok: true, cadence: { kind: "interval", interval_secs: secs } };
    }
    const fields = text.split(" ");
    const cronOk = fields.length === CRON_FIELD_COUNT &&
      fields.every((f, i) => f.split(",").every(p => cronPartOk(p, CRON_BOUNDS[i])));
    return cronOk ? { ok: true, cadence: { kind: "cron", expression: text } }
      : { ok: false, error: "Use an interval like 30m or a 5-field UTC cron" };
  }

  function cadenceToText(cadence) {
    if (!isObj(cadence)) return "";
    if (cadence.kind === "cron") return String(cadence.expression || "");
    const secs = Number(cadence.interval_secs);
    if (!Number.isFinite(secs) || secs <= 0) return "";
    for (const unit of ["d", "h", "m"]) if (secs % SECONDS_PER_UNIT[unit] === 0) return secs / SECONDS_PER_UNIT[unit] + unit;
    return secs + "s";
  }

  function validateLoopFields(f) {
    const errors = [];
    if (f.name !== undefined) { const e = checkText(f.name, "Name", MAX_LOOP_NAME_BYTES); if (e) errors.push(e); }
    if (f.prompt !== undefined) { const e = checkText(f.prompt, "Prompt", MAX_LOOP_PROMPT_BYTES); if (e) errors.push(e); }
    if (f.cadence !== undefined) { const c = parseCadence(f.cadence); if (!c.ok) errors.push(c.error); }
    if (f.provider !== undefined && !PROVIDER_RE.test(String(f.provider))) errors.push("Provider must match [a-z0-9_-]{1,32}");
    return errors;
  }

  function validateHookFields(f, partial) {
    const errors = [];
    const need = key => !partial || f[key] !== undefined;
    if (need("name")) { const e = checkText(f.name, "Name", MAX_HOOK_NAME_BYTES); if (e) errors.push(e); }
    if (need("command")) { const e = checkText(f.command, "Command", MAX_HOOK_COMMAND_BYTES); if (e) errors.push(e); }
    if (f.description && utf8Bytes(f.description) > MAX_HOOK_DESCRIPTION_BYTES) errors.push("Description exceeds " + MAX_HOOK_DESCRIPTION_BYTES + " UTF-8 bytes");
    if (f.args !== undefined && (!Array.isArray(f.args) || f.args.length > MAX_HOOK_ARGS)) errors.push("At most " + MAX_HOOK_ARGS + " arguments");
    if (need("cadence")) { const c = parseCadence(f.cadence, MIN_HOOK_INTERVAL_SECS); if (!c.ok) errors.push(c.error); }
    if (f.timeout_ms !== undefined && !(Number.isInteger(f.timeout_ms) && f.timeout_ms >= MIN_HOOK_TIMEOUT_MS && f.timeout_ms <= MAX_HOOK_TIMEOUT_MS)) {
      errors.push("Timeout must be " + MIN_HOOK_TIMEOUT_MS + "-" + MAX_HOOK_TIMEOUT_MS + " ms");
    }
    return errors;
  }

  // ---------- Hook modes ----------
  // Server capability fields win; the static table is only the fallback for older daemons.
  function resolveHookModes(liveHooks) {
    const available = isObj(liveHooks) && liveHooks.available === true && Array.isArray(liveHooks.modules);
    const live = new Map(available ? liveHooks.modules.filter(m => isObj(m) && m.key).map(m => [m.key, m]) : []);
    const rows = HOOK_MODES.map(mode => {
      const reported = live.has(mode.key); // a mode absent from the report is never editable
      const m = live.get(mode.key) || {};
      const capability = typeof m.capability === "string" ? m.capability : mode.capability;
      const editable = typeof m.editable === "boolean" ? m.editable : capability === CAP_DAEMON_TOGGLE;
      const note = !available ? "Daemon hook status unavailable."
        : !reported && capability === CAP_DAEMON_TOGGLE ? "Not reported by the daemon." : CAPABILITY_NOTES[capability] || "";
      return {
        key: mode.key, label: m.label || mode.label, desc: m.desc || "", event: m.event || mode.event,
        capability, editable: editable && available && reported, enabled: boolOrNull(m.enabled), note,
      };
    });
    for (const [key, m] of live) {
      if (!HOOK_MODES.some(x => x.key === key)) {
        rows.push({ key, label: m.label || key, desc: m.desc || "", event: m.event || "", capability: m.capability || "unknown",
          editable: m.editable === true, enabled: boolOrNull(m.enabled), note: "" });
      }
    }
    return rows;
  }

  // ---------- Controller ----------
  function createController(cfg) {
    const fetchFn = (cfg && cfg.fetch) || (typeof fetch === "function" ? fetch.bind(globalThis) : null);
    const call = (method, url, body) => apiJson(fetchFn, method, url, body);
    const state = { hooks: null, hookRows: [], loops: new Map(), customLoops: new Map(), customHooks: new Map(), schedules: [] };

    const loadHookModes = liveHooks => (state.hooks = liveHooks || null, state.hookRows = resolveHookModes(state.hooks));

    async function setHookMode(key, enabled) {
      const row = state.hookRows.find(r => r.key === key);
      if (!row) return fail("unknown_hook_mode");
      if (!row.editable) return fail("hook_mode_not_editable");
      const prev = row.enabled;
      row.enabled = Boolean(enabled); // optimistic
      const routes = await getV1Routes();
      const res = await call("POST", routes.postHookModulesToggle || HOOK_TOGGLE_PATH, { hook: key, enabled: Boolean(enabled) });
      if (!res.ok) { row.enabled = prev; return res; }
      // Success must carry authoritative state: a full hooks report or the saved boolean.
      if (isObj(res.data) && isObj(res.data.hooks)) loadHookModes(res.data.hooks);
      else if (isObj(res.data) && typeof res.data.enabled === "boolean") row.enabled = res.data.enabled;
      else { row.enabled = prev; return fail("missing_hook_state", res.status); }
      return res;
    }

    // Custom hooks (supportsDaemonApi: true) live in /v1/hook-timers.
    function hookBody(f) {
      const body = {};
      for (const k of ["name", "description", "command", "args", "working_dir", "env", "timeout_ms", "max_runs"]) {
        if (f[k] !== undefined) body[k] = f[k];
      }
      if (f.cadence !== undefined) body.cadence = parseCadence(f.cadence, MIN_HOOK_INTERVAL_SECS).cadence;
      if (f.active !== undefined) body.status = statusFor(f.active);
      return body;
    }
    const keepHook = rec => { if (isObj(rec) && rec.id) state.customHooks.set(rec.id, rec); return rec; };
    const hookRecord = res => (isObj(res.data) && isObj(res.data.hook_timer) && res.data.hook_timer.id ? res.data.hook_timer : null);

    async function listCustomHooks() {
      const routes = await getV1Routes();
      const res = await call("GET", routes.getHookTimers || HOOK_TIMERS_PATH);
      if (!res.ok) return res;
      state.customHooks.clear();
      ((res.data && res.data.hook_timers) || []).forEach(keepHook);
      return Object.assign(res, { items: Array.from(state.customHooks.values()) });
    }
    async function createCustomHook(fields) {
      const errors = validateHookFields(fields, false);
      if (errors.length) return Object.assign(fail("invalid_input"), { errors });
      const routes = await getV1Routes();
      const res = await call("POST", routes.postHookTimers || HOOK_TIMERS_PATH, hookBody(fields));
      if (!res.ok) return res;
      const rec = hookRecord(res);
      return rec ? Object.assign(res, { item: keepHook(rec) }) : fail("missing_hook_timer_record", res.status);
    }
    async function updateCustomHook(id, patch) {
      if (!state.customHooks.has(id)) return fail("unknown_custom_hook");
      const errors = validateHookFields(patch, true);
      if (errors.length) return Object.assign(fail("invalid_input"), { errors });
      const prev = state.customHooks.get(id);
      if (patch.active !== undefined) state.customHooks.set(id, Object.assign({}, prev, { status: statusFor(patch.active) }));
      const res = await call("PATCH", (await routeFor("getHookTimers", HOOK_TIMERS_PATH)) + "/" + encodeURIComponent(id), hookBody(patch));
      const rec = res.ok ? hookRecord(res) : null;
      if (!rec) { state.customHooks.set(id, prev); return res.ok ? fail("missing_hook_timer_record", res.status) : res; }
      return Object.assign(res, { item: keepHook(rec) });
    }
    async function deleteCustomHook(id) {
      const prev = state.customHooks.get(id);
      if (!prev) return fail("unknown_custom_hook");
      state.customHooks.delete(id);
      const res = await call("DELETE", (await routeFor("getHookTimers", HOOK_TIMERS_PATH)) + "/" + encodeURIComponent(id));
      if (!res.ok) state.customHooks.set(id, prev);
      return res;
    }
    const runCustomHook = async id =>
      call("POST", (await routeFor("getHookTimers", HOOK_TIMERS_PATH)) + "/" + encodeURIComponent(id) + RUN_SUFFIX, {});

    // Curated catalog loops: server is the only source of truth.
    function loopsFrom(data) {
      if (!isObj(data)) return [];
      if (Array.isArray(data.loops)) return data.loops;
      const g = isObj(data.groups) ? data.groups : {};
      return [].concat(g.improvement || [], g.autopilot || []);
    }
    async function loadCatalog() {
      const routes = await getV1Routes();
      const res = await call("GET", routes.getLoopsCatalog || LOOPS_CATALOG_PATH);
      if (!res.ok) return res;
      state.loops.clear();
      for (const entry of loopsFrom(res.data)) if (isObj(entry) && entry.id) state.loops.set(entry.id, entry);
      return Object.assign(res, { items: Array.from(state.loops.values()) });
    }
    // Missing/null enrollment fields stay explicitly unknown instead of reading as OFF/paused.
    function switchState(entry) {
      const active = boolOrNull(entry.effective_active);
      const status = active === null ? STATUS_UNKNOWN : active ? STATUS_RUNNING : STATUS_INACTIVE;
      return { checked: boolOrNull(entry.opted_in), active, status, reason: active === true ? null : entry.inactive_reason || STATUS_UNKNOWN };
    }
    async function writeLoop(id, body, optimistic) {
      const prev = state.loops.get(id);
      if (!prev) return fail("unknown_loop_id");
      if (optimistic) state.loops.set(id, Object.assign({}, prev, optimistic));
      const routes = await getV1Routes();
      const res = await call("POST", routes.postLoopsToggle || LOOPS_TOGGLE_PATH, Object.assign({ id }, body));
      const next = res.ok && res.data && isObj(res.data.loop) ? res.data.loop : null;
      if (!next) { state.loops.set(id, prev); return res.ok ? fail("missing_loop_record", res.status) : res; }
      state.loops.set(id, next);
      return Object.assign(res, { item: next });
    }
    // The optimistic flip never claims effective_active; only the server reply can.
    const setLoopEnrollment = (id, on) =>
      writeLoop(id, { enabled: Boolean(on) }, { opted_in: Boolean(on), enabled: Boolean(on), effective_active: false, inactive_reason: "pending" });
    async function saveLoopEdits(id, edits) {
      const prev = state.loops.get(id);
      if (!prev) return fail("unknown_loop_id");
      const body = {};
      for (const k of ["name", "prompt", "cadence", "provider"]) if (edits[k] !== undefined && edits[k] !== prev[k]) body[k] = edits[k];
      const errors = validateLoopFields(body);
      if (errors.length) return Object.assign(fail("invalid_input"), { errors });
      if (!Object.keys(body).length) return { ok: true, status: NO_HTTP_STATUS, error: null, data: null, item: prev, unchanged: true };
      return writeLoop(id, body, null);
    }

    // Custom loops are native schedules; rebuilt from server records on every load.
    const isRunNowRecord = rec => rec.auto_retire || String(rec.name || "").startsWith(RUN_NOW_NAME_PREFIX);
    function toCustomLoop(rec) {
      const known = rec.status === STATUS_ACTIVE || rec.status === STATUS_PAUSED;
      return { id: rec.id, name: rec.name, prompt: rec.prompt, cadence: cadenceToText(rec.cadence), provider: rec.provider || DEFAULT_PROVIDER,
        active: known ? rec.status === STATUS_ACTIVE : null, status: known ? rec.status : STATUS_UNKNOWN, isCustom: true, useScheduleProvider: rec.use_schedule_provider === true };
    }
    async function loadSchedules() {
      const routes = await getV1Routes();
      const res = await call("GET", routes.getSchedules || SCHEDULES_PATH);
      if (!res.ok) return res;
      state.schedules = ((res.data && res.data.schedules) || []).filter(isObj);
      state.customLoops.clear();
      for (const rec of state.schedules) {
        if (rec.id && rec.category === CUSTOM_CATEGORY && !isRunNowRecord(rec)) state.customLoops.set(rec.id, toCustomLoop(rec));
      }
      return Object.assign(res, { items: Array.from(state.customLoops.values()) });
    }
    async function createCustomLoop(fields) {
      const f = Object.assign({ provider: DEFAULT_PROVIDER }, fields);
      const errors = validateLoopFields({ name: f.name, prompt: f.prompt, cadence: f.cadence, provider: f.provider });
      if (errors.length) return Object.assign(fail("invalid_input"), { errors });
      const routes = await getV1Routes();
      const res = await call("POST", routes.postSchedules || SCHEDULES_PATH, {
        name: f.name.trim(), prompt: f.prompt, cadence: parseCadence(f.cadence).cadence, ...scheduleProvider(f.provider),
        category: CUSTOM_CATEGORY, status: statusFor(f.active !== false),
      });
      const rec = res.ok && res.data && res.data.schedule;
      if (!isObj(rec) || !rec.id) return res.ok ? fail("missing_schedule_record", res.status) : res;
      state.schedules.push(rec);
      state.customLoops.set(rec.id, toCustomLoop(rec));
      return Object.assign(res, { item: state.customLoops.get(rec.id) });
    }
    async function setCustomLoopActive(id, on) {
      const prev = state.customLoops.get(id);
      if (!prev) return fail("unknown_custom_loop");
      state.customLoops.set(id, Object.assign({}, prev, { active: Boolean(on) }));
      const res = await call("PATCH", (await routeFor("getSchedules", SCHEDULES_PATH)) + "/" + encodeURIComponent(id), { status: statusFor(on) });
      const rec = res.ok && res.data && res.data.schedule;
      if (!isObj(rec) || !rec.id) { state.customLoops.set(id, prev); return res.ok ? fail("missing_schedule_record", res.status) : res; }
      state.customLoops.set(id, toCustomLoop(rec));
      return Object.assign(res, { item: state.customLoops.get(id) });
    }
    async function deleteCustomLoop(id) {
      const prev = state.customLoops.get(id);
      if (!prev) return fail("unknown_custom_loop");
      state.customLoops.delete(id);
      const res = await call("DELETE", (await routeFor("getSchedules", SCHEDULES_PATH)) + "/" + encodeURIComponent(id));
      if (!res.ok) state.customLoops.set(id, prev);
      return res;
    }

    // Run Now: custom loops run their own schedule; catalog loops reuse or create one paused one-shot schedule.
    const runSchedule = async id =>
      call("POST", (await routeFor("getSchedules", SCHEDULES_PATH)) + "/" + encodeURIComponent(id) + RUN_SUFFIX, {});
    const oneShotCategory = entry => entry.id === CALIBRATION_LOOP_ID ? "model_calibration"
      : (entry.category === "autopilot" ? "autopilot" : CUSTOM_CATEGORY);
    async function runLoopNow(id) {
      const custom = state.customLoops.get(id);
      if (custom) {
        if (custom.provider !== DEFAULT_PROVIDER && !custom.useScheduleProvider) {
          const res = await call("PATCH", (await routeFor("getSchedules", SCHEDULES_PATH)) + "/" + encodeURIComponent(id),
            { use_schedule_provider: true });
          if (!res.ok) return res;
          const rec = res.data && res.data.schedule;
          if (!rec || rec.id !== id || rec.use_schedule_provider !== true) return fail("missing_schedule_record", res.status);
          state.customLoops.set(id, toCustomLoop(rec));
        }
        return runSchedule(id);
      }
      const entry = state.loops.get(id);
      if (!entry) return fail("unknown_loop_id");
      const errors = validateLoopFields({ prompt: entry.prompt, cadence: entry.cadence });
      if (errors.length) return Object.assign(fail("invalid_input"), { errors });
      const name = RUN_NOW_NAME_PREFIX + id, provider = entry.provider || DEFAULT_PROVIDER, category = oneShotCategory(entry);
      let rec = state.schedules.find(s => s.name === name && s.status === STATUS_PAUSED && s.max_iterations === ONE_SHOT_RUNS &&
        s.prompt === entry.prompt && (s.provider || DEFAULT_PROVIDER) === provider && s.category === category &&
        Boolean(s.use_schedule_provider) === (provider !== DEFAULT_PROVIDER));
      if (!rec) {
        const routes = await getV1Routes();
        const created = await call("POST", routes.postSchedules || SCHEDULES_PATH, {
          name, prompt: entry.prompt, cadence: parseCadence(entry.cadence).cadence,
          ...scheduleProvider(provider), category, status: STATUS_PAUSED, max_iterations: ONE_SHOT_RUNS, auto_retire: true,
        });
        rec = created.ok && created.data && created.data.schedule;
        if (!isObj(rec) || !rec.id) return created.ok ? fail("missing_schedule_record", created.status) : created;
        state.schedules.push(rec);
      }
      const result = await runSchedule(rec.id);
      if (result.ok) state.schedules = state.schedules.filter(item => item.id !== rec.id);
      return Object.assign(result, { scheduleId: rec.id });
    }

    const reload = () => Promise.all([loadCatalog(), loadSchedules(), listCustomHooks()]);

    return {
      state, loadHookModes, setHookMode, listCustomHooks, createCustomHook, updateCustomHook,
      deleteCustomHook, runCustomHook, loadCatalog, switchState, setLoopEnrollment, saveLoopEdits,
      loadSchedules, createCustomLoop, setCustomLoopActive, deleteCustomLoop, runLoopNow, reload,
    };
  }

  // ---------- Rendering ----------
  function el(doc, tag, props, children) {
    const fn = (typeof window !== "undefined" && window.fwDocElProps) || globalThis.fwDocElProps || domHelpers?.fwDocElProps;
    if (typeof fn === "function") return fn(doc, tag, props, children);
    const node = doc.createElement(tag);
    for (const [k, v] of Object.entries(props || {})) if (k === "attrs") { for (const [ak, av] of Object.entries(v)) node.setAttribute(ak, String(av)); } else if (v !== undefined) node[k] = v;
    for (const c of children || []) if (c) node.append(c);
    return node;
  }

  function switchButton(doc, checked, disabled, label, onClick) {
    if (checked === null) return el(doc, "span", { className: "tag mono", textContent: "Unknown" });
    const btn = el(doc, "button", { type: "button", className: "fw-switch", disabled,
      attrs: { role: "switch", "aria-checked": String(checked), "aria-label": label } });
    if (onClick && !disabled) btn.addEventListener("click", onClick);
    return btn;
  }

  function runButton(doc, onClick) {
    const btn = el(doc, "button", { type: "button", className: "mini-btn", textContent: "Run now" });
    btn.addEventListener("click", onClick);
    return btn;
  }

  function renderHookModes(doc, host, rows, onToggle) {
    host.replaceChildren(...rows.map(row => el(doc, "div", { className: "fw-hook-mode-row",
      attrs: { "data-hook-key": row.key, "data-capability": row.capability } }, [
      el(doc, "span", { className: "fw-hook-mode-name", textContent: row.label }),
      el(doc, "span", { className: "fw-hook-mode-sub", textContent: [row.event, row.note].filter(Boolean).join(" · ") }),
      row.capability === CAP_DAEMON_TOGGLE || row.editable
        ? switchButton(doc, row.enabled, !row.editable, row.label, () => onToggle && onToggle(row.key, row.enabled !== true))
        : el(doc, "span", { className: "fw-hook-mode-state", textContent: row.enabled === null ? "Unknown" : row.enabled ? "On" : "Off" }),
    ])));
  }

  function renderLoops(doc, host, controller, handlers) {
    const h = handlers || {};
    const rows = Array.from(controller.state.loops.values()).map(entry => {
      const sw = controller.switchState(entry);
      return el(doc, "div", { className: "fw-loop-row", attrs: { "data-loop-id": entry.id } }, [
        el(doc, "span", { className: "fw-loop-name", textContent: entry.name || entry.id }),
        el(doc, "span", { className: "fw-loop-sub", textContent: entry.cadence + " · " +
          (sw.status === STATUS_UNKNOWN ? "Status unknown" : sw.active ? "Running" : "Inactive: " + sw.reason) }),
        switchButton(doc, sw.checked, false, entry.name || entry.id, () => h.onEnroll && h.onEnroll(entry.id, !sw.checked)),
        runButton(doc, () => h.onRunNow && h.onRunNow(entry.id)),
      ]);
    });
    for (const loop of controller.state.customLoops.values()) {
      rows.push(el(doc, "div", { className: "fw-loop-row is-custom", attrs: { "data-loop-id": loop.id } }, [
        el(doc, "span", { className: "fw-loop-name", textContent: loop.name }),
        el(doc, "span", { className: "fw-loop-sub", textContent: loop.cadence + " · " +
          (loop.active === null ? "Status unknown" : loop.active ? "Active" : "Paused") }),
        switchButton(doc, loop.active, false, loop.name, () => h.onCustomActive && h.onCustomActive(loop.id, !loop.active)),
        runButton(doc, () => h.onRunNow && h.onRunNow(loop.id)),
      ]));
    }
    host.replaceChildren(...rows);
  }

  const exported = {
    createController, resolveHookModes, parseCadence, cadenceToText, validateLoopFields, validateHookFields,
    renderHookModes, renderLoops, apiJson, utf8Bytes, HOOK_MODES, CAPABILITY_NOTES,
    CAP_DAEMON_TOGGLE, CAP_SELF_OPT_IN, CAP_CLIENT_INSTALL, RUN_NOW_NAME_PREFIX, ONE_SHOT_RUNS,
    STATUS_ACTIVE, STATUS_PAUSED, STATUS_RUNNING, STATUS_INACTIVE, STATUS_UNKNOWN, NO_HTTP_STATUS,
    MAX_LOOP_NAME_BYTES, MAX_LOOP_PROMPT_BYTES, MAX_CADENCE_BYTES,
    customHookSchema: { key: "hooks", label: "Custom Hook", plural: "Custom Hooks", supportsDaemonApi: true, endpoint: HOOK_TIMERS_PATH },
  };
  if (typeof window !== "undefined") window.__fwHooksLoopsController = exported;
  if (typeof module !== "undefined" && module.exports) module.exports = exported;
})();
