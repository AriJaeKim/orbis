/* Settings persistence bridge: standalone helpers that sit between the Settings UI and
   durable storage. Every helper reports "saved" only after the value was written AND read
   back identically, so the UI never claims a save that did not happen.
   - Experience Level: one bridge shared by the Experience Level control and Experience Presets.
   - Pro Operator Envelope: serialized PUT queue; a failed PUT rolls back to the
     authoritative server state (re-fetched), or the last confirmed state if that fails too.
   - License & Build: starts as unknown/loading, never as success; an import is reported
     verified only after a fresh GET (the daemon may restart to apply it) confirms it.
   - Quick Connect & Custom Core: sanitized, verified persistence helpers.
   Stores are injected ({ load, save }); createLocalStore and createHttpStore are provided.
   Endpoint defaults are named constants and can be overridden at mount. */
(function (host) {
  "use strict";
  const EXPERIENCE_LEVELS = Object.freeze(["default", "vibe", "engineer", "complex"]);
  const EXPERIENCE_ALIASES = Object.freeze({ new: "default", "new-to-ai": "default", simple: "vibe", pro: "complex" });
  const DEFAULT_EXPERIENCE_LEVEL = "default";
  const EXPERIENCE_STORAGE_KEY = "fw.settings.experienceLevel";
  const QUICK_CONNECT_STORAGE_KEY = "fw.settings.quickConnect";
  const CUSTOM_CORE_STORAGE_KEY = "fw.settings.customCore";
  let cachedV1Routes = (typeof globalThis !== "undefined" && globalThis.V1_ROUTES) || null;
  if (!cachedV1Routes && typeof require === "function") {
    try { cachedV1Routes = require("./generated/v1-routes.js").V1_ROUTES; } catch (_) {}
  }
  async function getV1Routes() {
    if (cachedV1Routes) return cachedV1Routes;
    const { V1_ROUTES } = await import("./generated/v1-routes.js");
    cachedV1Routes = V1_ROUTES;
    return V1_ROUTES;
  }
  const V1_ROOT = "/v1";
  const ENVELOPE_ENDPOINT = (cachedV1Routes && cachedV1Routes.getOperatorEnvelope) || (V1_ROOT + "/operator-envelope");
  const LICENSE_ENDPOINT = (cachedV1Routes && cachedV1Routes.getLicense) || (V1_ROOT + "/license");
  const LICENSE_IMPORT_ENDPOINT = (cachedV1Routes && cachedV1Routes.postLicenseImport) || (V1_ROOT + "/license/import");
  const LICENSE_PHASE = Object.freeze({ LOADING: "loading", READY: "ready", ERROR: "error" });
  const LICENSE_STATUS_UNKNOWN = "unknown";
  const LICENSE_STATUS_VALID = "valid";
  const LICENSE_STATUS_MISSING = "missing";
  const RESTART_VERIFY_ATTEMPTS = 5;
  const RESTART_VERIFY_DELAY_MS = 600;
  const CORE_MODES = Object.freeze(["bundled", "custom"]);
  const DEFAULT_CORE_MODE = "bundled";
  const CORE_ENDPOINT_MAX_LENGTH = 200;
  const CORE_BINARY_MAX_LENGTH = 260;
  const CORE_PROTOCOLS = Object.freeze(["http:", "https:"]);
  const PROVIDER_ID_PATTERN = /^[a-z][a-z0-9_-]{0,31}$/;
  const SECRET_FIELD_PATTERN = /(key|secret|token|password|credential)/i;
  const QUICK_CONNECT_FIELDS = Object.freeze(["enabled", "authMode", "envVar"]);
  const ENV_VAR_PATTERN = /^[A-Z_][A-Z0-9_]{0,63}$/;
  const AUTH_MODES = Object.freeze(["cli_oauth", "api_key_env", "none"]);
  const ERR = Object.freeze({
    INVALID: "invalid_value", WRITE: "write_failed", VERIFY: "verification_failed",
    HTTP: "http_error", UNREACHABLE: "daemon_unreachable", NOT_VERIFIED: "not_verified",
    READ: "read_failed", CORRUPT: "stored_value_invalid", ENVELOPE: "invalid_envelope"
  });
  /* Read outcome: "ready" only when durable state was actually read; never a silent default. */
  const READ_STATE = Object.freeze({ READY: "ready", UNKNOWN: "unknown" });
  const JSON_HEADERS = Object.freeze({ "Content-Type": "application/json" });

  function same(a, b) { return JSON.stringify(a) === JSON.stringify(b); }
  function clone(v) { return v === undefined ? undefined : JSON.parse(JSON.stringify(v)); }
  function fail(error, extra) { return Object.assign({ ok: false, saved: false, error }, extra || {}); }
  function message(e) { return (e && e.message) || String(e); }
  function isPlainObject(v) { return !!v && typeof v === "object" && !Array.isArray(v); }
  function unknown(error, extra) { return Object.assign({ ok: false, state: READ_STATE.UNKNOWN, error }, extra || {}); }

  /* A daemon envelope is valid only as a plain object with no error field and a hooks map of
     booleans. An HTTP 200 carrying {error: ...} or a malformed body is never a success. */
  function isValidEnvelope(data) {
    if (!isPlainObject(data) || "error" in data || !isPlainObject(data.hooks)) return false;
    return Object.values(data.hooks).every(v => typeof v === "boolean");
  }
  /* A PUT is confirmed only when the server echoes back every field that was sent. */
  function confirmsEnvelope(data, sent) {
    return isValidEnvelope(data) && Object.keys(sent).every(k => same(data[k], sent[k]));
  }

  /* Durable key/value store backed by a Storage-like object (localStorage). */
  function createLocalStore(opts) {
    const storage = opts.storage, key = opts.key;
    return {
      scope: "device",
      async load() {
        const raw = storage.getItem(key);
        return raw == null ? null : JSON.parse(raw);
      },
      async save(value) { storage.setItem(key, JSON.stringify(value)); }
    };
  }

  /* Durable store backed by a daemon JSON endpoint (GET reads, PUT writes). */
  function createHttpStore(opts) {
    const fetchFn = opts.fetch, url = opts.url, headers = opts.headers || (() => ({}));
    async function call(method, body) {
      const init = { method, cache: "no-store", credentials: "same-origin", headers: Object.assign({}, JSON_HEADERS, headers()) };
      if (body !== undefined) init.body = JSON.stringify(body);
      const res = await fetchFn(url, init);
      if (!res.ok) throw Object.assign(new Error(ERR.HTTP + " " + res.status), { status: res.status });
      return res.json().catch(() => null);
    }
    return { scope: "daemon", load: () => call("GET"), save: value => call("PUT", value) };
  }

  /* Write, then read back: "saved" is true only when the stored value matches. */
  async function persistVerified(store, value) {
    try { await store.save(value); } catch (e) { return fail(ERR.WRITE, { detail: message(e) }); }
    let back;
    try { back = await store.load(); } catch (e) { return fail(ERR.VERIFY, { detail: message(e) }); }
    if (!same(back, value)) return fail(ERR.VERIFY, { detail: "stored value differs" });
    return { ok: true, saved: true, value: clone(back), ...(store.scope && { scope: store.scope }) };
  }

  /* ── Experience Level (shared with Experience Presets) ── */
  function normalizeExperienceLevel(raw) {
    const v = String(raw == null ? "" : raw).trim().toLowerCase();
    if (EXPERIENCE_LEVELS.includes(v)) return v;
    return EXPERIENCE_ALIASES[v] || null;
  }

  function createExperienceLevelBridge(opts) {
    const store = opts.store;
    const listeners = new Set();
    let level = DEFAULT_EXPERIENCE_LEVEL, loaded = false, readState = null;
    function emit(source) { for (const fn of listeners) fn(level, source); }
    return {
      get: () => level,
      isLoaded: () => loaded,
      readState: () => readState,
      async load() {
        let stored;
        try { stored = await store.load(); } catch (e) {
          readState = READ_STATE.UNKNOWN;
          return unknown(ERR.READ, { level, persisted: false, detail: message(e) });
        }
        loaded = true;
        if (stored == null) { readState = READ_STATE.READY; return { ok: true, state: readState, level, persisted: false }; }
        const v = normalizeExperienceLevel(isPlainObject(stored) ? stored.level : null);
        if (!v) { readState = READ_STATE.UNKNOWN; return unknown(ERR.CORRUPT, { level, persisted: false }); }
        level = v;
        readState = READ_STATE.READY;
        emit("load");
        return { ok: true, state: readState, level, persisted: true };
      },
      async set(raw, source) {
        const v = normalizeExperienceLevel(raw);
        if (!v) return fail(ERR.INVALID, { level });
        const res = await persistVerified(store, { level: v });
        if (!res.ok) return Object.assign(res, { level });
        level = v;
        emit(source || "set");
        return { ok: true, saved: true, level };
      },
      subscribe(fn) { listeners.add(fn); return () => listeners.delete(fn); }
    };
  }

  /* ── Pro Operator Envelope: serialized PUT queue with authoritative rollback ── */
  function createEnvelopeQueue(opts) {
    const fetchFn = opts.fetch, url = opts.url || ENVELOPE_ENDPOINT;
    const headers = opts.headers || (() => ({})), onState = opts.onState || (() => {});
    let confirmed = null, view = null, tail = Promise.resolve(), pending = 0;
    function publish(reason) { onState(clone(view), { reason, pending, confirmed: clone(confirmed) }); }
    async function request(method, body) {
      const init = { method, cache: "no-store", credentials: "same-origin", headers: Object.assign({}, JSON_HEADERS, headers()) };
      if (body !== undefined) init.body = JSON.stringify(body);
      const res = await fetchFn(url, init);
      const data = await res.json().catch(() => null);
      if (!res.ok) throw Object.assign(new Error(ERR.HTTP + " " + res.status), { status: res.status });
      if (!isValidEnvelope(data)) throw new Error(ERR.ENVELOPE);
      if (method === "PUT" && !confirmsEnvelope(data, body)) throw new Error(ERR.VERIFY);
      return data;
    }
    async function hydrate() {
      try {
        confirmed = await request("GET");
        view = clone(confirmed);
        publish("hydrate");
        return { ok: true, state: clone(view) };
      } catch (e) { return { ok: false, error: message(e), state: clone(view) }; }
    }
    function put(envelope) {
      const next = clone(envelope);
      pending += 1;
      view = clone(next);
      publish("optimistic");
      const run = tail.then(async () => {
        try {
          confirmed = await request("PUT", next);
          if (pending === 1) view = clone(confirmed);
          return { ok: true, saved: true, state: clone(confirmed) };
        } catch (e) {
          let source = "authoritative";
          try { confirmed = await request("GET"); } catch (_) { source = "last_confirmed"; }
          view = clone(confirmed);
          return fail(ERR.WRITE, { detail: message(e), rolledBackTo: source, state: clone(confirmed) });
        } finally {
          pending -= 1;
          publish("settled");
        }
      });
      tail = run.catch(() => {});
      return run;
    }
    return {
      hydrate, put,
      idle: () => tail,
      state: () => clone(view),
      confirmed: () => clone(confirmed),
      pending: () => pending
    };
  }

  /* ── License & Build: honest initial state + restart-verified import ── */
  function classifyLicense(body) {
    if (!body || typeof body.status !== "string") {
      return { phase: LICENSE_PHASE.ERROR, status: LICENSE_STATUS_UNKNOWN, ok: false, label: "License status unknown" };
    }
    if (body.status === LICENSE_STATUS_MISSING && body.perpetual_fallback === true) {
      return { phase: LICENSE_PHASE.READY, status: body.status, ok: true, label: "Local · Unlocked" };
    }
    const ok = body.valid === true && body.status === LICENSE_STATUS_VALID;
    return { phase: LICENSE_PHASE.READY, status: body.status, ok, edition: body.edition || null,
      label: ok ? "Licensed" : "License " + body.status };
  }

  function createLicenseBridge(opts) {
    const fetchFn = opts.fetch, onState = opts.onState || (() => {});
    const sleep = opts.sleep || (ms => new Promise(r => setTimeout(r, ms)));
    const attempts = opts.verifyAttempts || RESTART_VERIFY_ATTEMPTS;
    const delayMs = opts.verifyDelayMs == null ? RESTART_VERIFY_DELAY_MS : opts.verifyDelayMs;
    let state = { phase: LICENSE_PHASE.LOADING, status: LICENSE_STATUS_UNKNOWN, ok: false, label: "Checking license…" };
    function set(next) { state = next; onState(Object.assign({}, state)); return Object.assign({}, state); }
    async function readLicense() {
      const routes = await getV1Routes();
      const res = await fetchFn(routes.getLicense || LICENSE_ENDPOINT, { cache: "no-store", credentials: "same-origin" });
      return res.ok ? res.json().catch(() => null) : null;
    }
    async function refresh() {
      set(Object.assign({}, state, { phase: LICENSE_PHASE.LOADING }));
      try { return set(classifyLicense(await readLicense())); }
      catch (_) { return set(classifyLicense(null)); }
    }
    async function importLicense(text) {
      const clean = String(text || "").trim();
      if (!clean) return fail(ERR.INVALID, { verified: false, state: Object.assign({}, state) });
      let accepted = false, why = "";
      try {
        const routes = await getV1Routes();
        const res = await fetchFn(routes.postLicenseImport || LICENSE_IMPORT_ENDPOINT, { method: "POST", cache: "no-store", credentials: "same-origin", headers: JSON_HEADERS, body: clean });
        const body = await res.json().catch(() => null);
        accepted = res.ok && !!body && body.valid === true && body.status === LICENSE_STATUS_VALID;
        if (!accepted) why = res.ok && body ? "license " + body.status : (body && body.error && (body.error.code || body.error)) || ERR.HTTP + " " + res.status;
      } catch (_) { why = ERR.UNREACHABLE; }
      if (!accepted) return fail(ERR.NOT_VERIFIED, { verified: false, detail: why, state: Object.assign({}, state) });
      set(Object.assign({}, state, { phase: LICENSE_PHASE.LOADING, label: "Verifying after restart…" }));
      for (let i = 0; i < attempts; i += 1) {
        let next = null;
        try { next = classifyLicense(await readLicense()); } catch (_) { next = null; }
        if (next && next.ok && next.status === LICENSE_STATUS_VALID) {
          return { ok: true, saved: true, verified: true, state: set(next) };
        }
        if (i + 1 < attempts) await sleep(delayMs);
      }
      const after = set(classifyLicense(null));
      return fail(ERR.NOT_VERIFIED, { verified: false, detail: "reload did not confirm license", state: after });
    }
    return { state: () => Object.assign({}, state), refresh, importLicense };
  }

  /* ── Quick Connect: per-provider toggles; secrets are never persisted ── */
  function sanitizeQuickConnect(entry) {
    if (!entry || typeof entry !== "object") return null;
    if (Object.keys(entry).some(k => !QUICK_CONNECT_FIELDS.includes(k) || SECRET_FIELD_PATTERN.test(k))) return null;
    const out = {};
    if ("enabled" in entry) { if (typeof entry.enabled !== "boolean") return null; out.enabled = entry.enabled; }
    if ("authMode" in entry) { if (!AUTH_MODES.includes(entry.authMode)) return null; out.authMode = entry.authMode; }
    if ("envVar" in entry) { if (!ENV_VAR_PATTERN.test(String(entry.envVar))) return null; out.envVar = entry.envVar; }
    return out;
  }

  /* Lenient scrub for already-stored entries: keep only allowed, valid fields so a legacy
     secret-bearing entry is cleaned on the next write instead of being carried forward. */
  function scrubQuickConnect(entry) {
    const out = {};
    if (!isPlainObject(entry)) return out;
    for (const k of QUICK_CONNECT_FIELDS) {
      if (k in entry) { const one = sanitizeQuickConnect({ [k]: entry[k] }); if (one) Object.assign(out, one); }
    }
    return out;
  }
  function scrubQuickConnectMap(all) {
    const out = {};
    for (const id of Object.keys(all)) if (PROVIDER_ID_PATTERN.test(id)) out[id] = scrubQuickConnect(all[id]);
    return out;
  }

  function createQuickConnectStore(opts) {
    const store = opts.store;
    /* Fails closed: a read error or corrupt value is reported, never turned into {}. */
    async function load() {
      let v;
      try { v = await store.load(); } catch (e) { return unknown(ERR.READ, { detail: message(e) }); }
      if (v == null) return { ok: true, state: READ_STATE.READY, value: {} };
      if (!isPlainObject(v)) return unknown(ERR.CORRUPT);
      return { ok: true, state: READ_STATE.READY, value: scrubQuickConnectMap(v) };
    }
    return {
      load,
      async setProvider(id, entry) {
        if (!PROVIDER_ID_PATTERN.test(String(id))) return fail(ERR.INVALID, { detail: "provider id" });
        const clean = sanitizeQuickConnect(entry);
        if (!clean) return fail(ERR.INVALID, { detail: "fields" });
        const read = await load();
        if (!read.ok) return fail(read.error, { state: READ_STATE.UNKNOWN, detail: "existing providers unreadable; nothing written" });
        const all = read.value;
        const next = Object.assign({}, all, { [id]: Object.assign({}, all[id], clean) });
        const res = await persistVerified(store, next);
        return res.ok ? { ok: true, saved: true, provider: id, value: next[id] } : res;
      }
    };
  }

  /* ── Custom Core: bundled vs. custom daemon/binary selection ── */
  function sanitizeCore(input) {
    if (!input || !CORE_MODES.includes(input.mode)) return null;
    if (input.mode === DEFAULT_CORE_MODE) return { mode: DEFAULT_CORE_MODE };
    const endpoint = String(input.endpoint || "").trim();
    const binary = String(input.binary || "").trim();
    if (!endpoint && !binary) return null;
    const out = { mode: "custom" };
    if (endpoint) {
      if (endpoint.length > CORE_ENDPOINT_MAX_LENGTH) return null;
      let u;
      try { u = new URL(endpoint); } catch (_) { return null; }
      if (!CORE_PROTOCOLS.includes(u.protocol) || u.username || u.password) return null;
      out.endpoint = u.origin + (u.pathname === "/" ? "" : u.pathname);
    }
    if (binary) {
      if (binary.length > CORE_BINARY_MAX_LENGTH || /[\0\r\n]/.test(binary)) return null;
      out.binary = binary;
    }
    return out;
  }

  function createCustomCoreStore(opts) {
    const store = opts.store;
    return {
      async load() {
        let v;
        try { v = await store.load(); } catch (e) { return unknown(ERR.READ, { detail: message(e) }); }
        if (v == null) return { ok: true, state: READ_STATE.READY, persisted: false, value: { mode: DEFAULT_CORE_MODE } };
        const clean = sanitizeCore(v);
        if (!clean) return unknown(ERR.CORRUPT);
        return { ok: true, state: READ_STATE.READY, persisted: true, value: clean };
      },
      async save(input) {
        const clean = sanitizeCore(input);
        if (!clean) return fail(ERR.INVALID);
        return persistVerified(store, clean);
      }
    };
  }

  const api = Object.freeze({
    EXPERIENCE_LEVELS, EXPERIENCE_STORAGE_KEY, QUICK_CONNECT_STORAGE_KEY, CUSTOM_CORE_STORAGE_KEY,
    ENVELOPE_ENDPOINT, LICENSE_ENDPOINT, LICENSE_IMPORT_ENDPOINT, LICENSE_PHASE, CORE_MODES, ERR, READ_STATE,
    createLocalStore, createHttpStore, persistVerified, isValidEnvelope,
    normalizeExperienceLevel, createExperienceLevelBridge,
    createEnvelopeQueue,
    classifyLicense, createLicenseBridge,
    sanitizeQuickConnect, scrubQuickConnect, createQuickConnectStore,
    sanitizeCore, createCustomCoreStore
  });
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  if (host.document) host.FWSettingsPersistence = api;
})(globalThis);
