/* Customizability command router. Plain-English commands from the Customizability Prompt
   are matched against a fixed grammar and dispatched to persistent handlers. Results are
   honest: a command is reported "saved" only when its handler returns saved === true.
   Unrecognized commands, and recognized commands that have no persistent handler, are
   rejected explicitly with saved: false so the UI never claims a save that did not happen.
   bridgeHandlers() wires the grammar to FWSettingsPersistence bridge objects.
   Raw command text never leaves routeOne: results and feedback carry only a structured
   action label built from grammar-validated arguments, because typed text can hold
   tokens (?token=...), credentials or other secrets. */
(function (host) {
  "use strict";
  const COMMAND_SEPARATOR = /\s*(?:\+|;|\band then\b)\s*/i;
  const MAX_COMMAND_LENGTH = 240;
  const MAX_COMMANDS_PER_INPUT = 8;
  const STATUS = Object.freeze({
    SAVED: "saved", REJECTED: "rejected", FAILED: "failed", PARTIAL: "partial", EMPTY: "empty"
  });
  const REASON = Object.freeze({
    UNKNOWN: "unknown_command", NO_HANDLER: "no_persistent_handler", NOT_SAVED: "handler_did_not_save",
    THREW: "handler_error", TOO_LONG: "command_too_long", TOO_MANY: "too_many_commands"
  });
  const COMMAND_IDS = Object.freeze({
    EXPERIENCE: "experience.set", CORE_BUNDLED: "core.bundled", CORE_CUSTOM: "core.custom",
    QUICK_CONNECT: "quickConnect.toggle", ENVELOPE: "envelope.set"
  });
  const ON_WORDS = Object.freeze(["on", "enable", "enabled", "connect", "allow"]);
  const ERROR_CODE_PATTERN = /^[a-z][a-z0-9_]{0,47}$/;
  const LABELS = Object.freeze({
    UNKNOWN: "Unrecognized command", TOO_LONG: "Command too long", CUSTOM_CORE: "Core: custom"
  });

  /* Grammar: each entry maps a regex to a command id and an argument extractor. */
  const COMMANDS = Object.freeze([
    { id: COMMAND_IDS.EXPERIENCE,
      pattern: /^(?:set |switch |use )?(?:experience|tier|mode)(?: level)?(?: to| =)? (default|vibe|engineer|complex|simple|pro)$/i,
      args: m => ({ level: m[1].toLowerCase() }) },
    { id: COMMAND_IDS.EXPERIENCE,
      pattern: /^(?:switch to |use )?(default|vibe|engineer|complex) (?:mode|tier|level)$/i,
      args: m => ({ level: m[1].toLowerCase() }) },
    { id: COMMAND_IDS.CORE_BUNDLED,
      pattern: /^(?:use |switch to )?(?:the )?bundled(?: rust)? core$/i,
      args: () => ({ mode: "bundled" }) },
    { id: COMMAND_IDS.CORE_CUSTOM,
      pattern: /^(?:use |connect )?(?:a )?custom core (?:at |endpoint |url )?(https?:\/\/\S+)$/i,
      args: m => ({ mode: "custom", endpoint: m[1] }) },
    { id: COMMAND_IDS.QUICK_CONNECT,
      pattern: /^(enable|disable|connect|disconnect) ([a-z][a-z0-9_-]{0,31})(?: provider)?(?: in quick connect)?$/i,
      args: m => ({ provider: m[2].toLowerCase(), enabled: ON_WORDS.includes(m[1].toLowerCase()) }) },
    { id: COMMAND_IDS.ENVELOPE,
      pattern: /^(?:pro |operator )?envelope ([a-z][a-z0-9_]{0,47}) (on|off|enable|disable)$/i,
      args: m => ({ key: m[1].toLowerCase(), enabled: ON_WORDS.includes(m[2].toLowerCase()) }) }
  ]);

  function normalize(text) {
    return String(text == null ? "" : text).trim().replace(/\s+/g, " ").replace(/[.!]+$/, "");
  }

  function recognize(text) {
    const clean = normalize(text);
    for (const entry of COMMANDS) {
      const m = clean.match(entry.pattern);
      if (m) return { id: entry.id, args: entry.args(m), text: clean };
    }
    return null;
  }

  function onOff(v) { return v ? "on" : "off"; }
  /* Only host[:port] of a custom core is shown: no credentials, path, query or fragment. */
  function safeHost(raw) {
    try { return new URL(raw).host || null; } catch (_) { return null; }
  }
  /* Structured, sanitized action label from grammar-validated args (never raw text). */
  function actionLabel(id, a) {
    switch (id) {
      case COMMAND_IDS.EXPERIENCE: return "Experience level: " + a.level;
      case COMMAND_IDS.CORE_BUNDLED: return "Core: bundled";
      case COMMAND_IDS.CORE_CUSTOM: { const h = safeHost(a.endpoint); return h ? LABELS.CUSTOM_CORE + " (" + h + ")" : LABELS.CUSTOM_CORE; }
      case COMMAND_IDS.QUICK_CONNECT: return "Quick Connect: " + a.provider + " " + onOff(a.enabled);
      case COMMAND_IDS.ENVELOPE: return "Envelope: " + a.key + " " + onOff(a.enabled);
      default: return LABELS.UNKNOWN;
    }
  }
  /* Handler errors are surfaced only as machine codes; free text (which may echo input) is dropped. */
  function errorCode(v, fallback) {
    return typeof v === "string" && ERROR_CODE_PATTERN.test(v) ? v : fallback;
  }

  function reject(label, reason, extra) {
    return Object.assign({ ok: false, saved: false, status: STATUS.REJECTED, reason, label }, extra || {});
  }

  function createCustomizabilityRouter(opts) {
    const handlers = Object.assign({}, (opts && opts.handlers) || {});

    async function routeOne(raw) {
      const text = normalize(raw);
      if (text.length > MAX_COMMAND_LENGTH) return reject(LABELS.TOO_LONG, REASON.TOO_LONG);
      const hit = recognize(text);
      if (!hit) return reject(LABELS.UNKNOWN, REASON.UNKNOWN);
      const label = actionLabel(hit.id, hit.args);
      const handler = handlers[hit.id];
      if (typeof handler !== "function") return reject(label, REASON.NO_HANDLER, { id: hit.id });
      let result;
      try { result = await handler(hit.args); }
      catch (e) {
        return { ok: false, saved: false, status: STATUS.FAILED, reason: REASON.THREW, id: hit.id,
          label, detail: errorCode(e && e.code, REASON.THREW) };
      }
      if (!result || result.saved !== true) {
        return { ok: false, saved: false, status: STATUS.FAILED, reason: REASON.NOT_SAVED, id: hit.id,
          label, detail: result && result.error ? errorCode(result.error, REASON.NOT_SAVED) : null };
      }
      return { ok: true, saved: true, status: STATUS.SAVED, id: hit.id, label };
    }

    async function route(input) {
      const parts = String(input == null ? "" : input).split(COMMAND_SEPARATOR).map(normalize).filter(Boolean);
      if (!parts.length) return { ok: false, saved: false, status: STATUS.EMPTY, results: [] };
      if (parts.length > MAX_COMMANDS_PER_INPUT) {
        return { ok: false, saved: false, status: STATUS.REJECTED, reason: REASON.TOO_MANY, results: [] };
      }
      const results = [];
      for (const part of parts) results.push(await routeOne(part));
      const savedCount = results.filter(r => r.saved).length;
      let status = STATUS.PARTIAL;
      if (savedCount === results.length) status = STATUS.SAVED;
      else if (savedCount === 0) status = results.every(r => r.status === STATUS.REJECTED) ? STATUS.REJECTED : STATUS.FAILED;
      return { ok: savedCount === results.length, saved: savedCount === results.length, status, savedCount, results };
    }

    return {
      route,
      recognize,
      supports: id => typeof handlers[id] === "function",
      register(id, fn) {
        if (!Object.values(COMMAND_IDS).includes(id)) throw new Error(REASON.UNKNOWN + ": " + id);
        if (typeof fn !== "function") throw new TypeError("handler must be a function");
        handlers[id] = fn;
      }
    };
  }

  /* Map router commands onto settings_persistence_bridge objects. Only the bridges that
     are supplied get handlers, so a missing bridge rejects instead of faking success. */
  function bridgeHandlers(bridges) {
    const b = bridges || {}, out = {};
    if (b.experience) out[COMMAND_IDS.EXPERIENCE] = a => b.experience.set(a.level, "customizability");
    if (b.core) {
      out[COMMAND_IDS.CORE_BUNDLED] = a => b.core.save(a);
      out[COMMAND_IDS.CORE_CUSTOM] = a => b.core.save(a);
    }
    if (b.quickConnect) out[COMMAND_IDS.QUICK_CONNECT] = a => b.quickConnect.setProvider(a.provider, { enabled: a.enabled });
    if (b.envelope) {
      out[COMMAND_IDS.ENVELOPE] = a => {
        const base = b.envelope.confirmed();
        if (!base || typeof base !== "object") return { saved: false, error: "envelope_not_loaded" };
        const hooks = Object.assign({}, base.hooks, { [a.key]: a.enabled });
        return b.envelope.put(Object.assign({}, base, { hooks }));
      };
    }
    return out;
  }

  function describe(result) {
    if (!result || !result.results) return "Nothing was saved.";
    if (result.status === STATUS.EMPTY) return "Type a command to apply.";
    if (result.reason === REASON.TOO_MANY) return "Too many commands at once — nothing was saved.";
    return result.results.map(r => {
      if (r.saved) return "Saved: " + r.label;
      if (r.reason === REASON.UNKNOWN) return "Not recognized (nothing saved)";
      if (r.reason === REASON.TOO_LONG) return "Command too long (nothing saved)";
      if (r.reason === REASON.NO_HANDLER) return "Not available yet (nothing saved): " + r.label;
      return "Not saved: " + r.label + (r.detail ? " (" + r.detail + ")" : "");
    }).join(" · ");
  }

  const api = Object.freeze({
    STATUS, REASON, COMMAND_IDS, COMMANDS,
    normalize, recognize, actionLabel, createCustomizabilityRouter, bridgeHandlers, describe
  });
  if (typeof module !== "undefined" && module.exports) module.exports = api;
  if (host.document) host.FWCustomizabilityRouter = api;
})(globalThis);
