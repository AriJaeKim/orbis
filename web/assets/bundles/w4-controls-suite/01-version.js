/*!
 * Fleet Watch — UX Wave 4 controls suite (zero dependencies, browser module)
 *
 * Exposes window.FW_WAVE4_CONTROLS:
 *   mountRuleBuilder(container, opts)                    Safety / Hook / Routing / Policy normalized builder
 *   createModelCheckboxDropdown(selectedModels, onChange) Ordered multi-select model chain
 *   mountProviderPacing(container, initialPacing, onSave) Editable provider quotas & pace
 *   createInstallScriptControl(providerId)                Update-or-install command + "Run as Script" (live check output)
 *   runProviderScript(providerId) / renderScriptRun(el, r) Read-only provider check via POST /v1/providers/script
 *
 * Persistence is identical in behaviour on both surfaces:
 *   - live (:8444)  -> POST /v1/toggles  (sections: custom_rules, provider_pacing)
 *   - Demo mode     -> localStorage only  (window.FWX_DEMO / window.FW_DEMO === true, or configure({demo:true}))
 *   If a live POST fails the value is also kept in localStorage so nothing is lost.
 *
 * Safety: every node is built with document.createElement + textContent. There is no innerHTML,
 * no insertAdjacentHTML and no inline handler attributes. "Run as Script" runs only the server's fixed,
 * read-only provider check (find CLI, print version, read sign-in state); install scripts are only
 * previewed and downloaded, never executed.
 */
(function (root) {
  "use strict";

  var VERSION = "1.0.0";

  /* ───────────────────────── configuration & persistence ───────────────────────── */

  var cfg = { demo: null, toggleUrl: "/v1/toggles", prefix: "fw_wave4_" };

  function isDemo() {
    if (typeof cfg.demo === "boolean") return cfg.demo;
    return Boolean(root.fwDemoActive?.() || root.FWX_DEMO === true || root.FW_DEMO === true);
  }

  function configure(next) {
    if (next && typeof next === "object") {
      if (typeof next.demo === "boolean" || next.demo === null) cfg.demo = next.demo;
      if (typeof next.toggleUrl === "string" && next.toggleUrl) cfg.toggleUrl = next.toggleUrl;
      if (typeof next.storagePrefix === "string" && next.storagePrefix) cfg.prefix = next.storagePrefix;
    }
    return { demo: isDemo(), toggleUrl: cfg.toggleUrl, storagePrefix: cfg.prefix };
  }

  function lsGet(key, fallback) {
    try {
      var raw = root.localStorage.getItem(cfg.prefix + key);
      return raw == null ? fallback : JSON.parse(raw);
    } catch (_) { return fallback; }
  }
  function lsSet(key, value) {
    try { root.localStorage.setItem(cfg.prefix + key, JSON.stringify(value)); return true; } catch (_) { return false; }
  }

  async function postToggles(update) {
    try {
      var res = await root.fetch(cfg.toggleUrl, {
        method: "POST", cache: "no-store",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(update)
      });
      if (!res.ok) return { ok: false, error: "HTTP " + res.status };
      var body = await res.json().catch(function () { return null; });
      return body && body.ok ? { ok: true, toggles: body.toggles } : { ok: false, error: (body && body.error) || "bad_response" };
    } catch (_) { return { ok: false, error: "offline" }; }
  }

  async function getToggles() {
    try {
      var res = await root.fetch(cfg.toggleUrl, { cache: "no-store" });
      if (!res.ok) return null;
      var body = await res.json();
      return body && typeof body === "object" ? body : null;
    } catch (_) { return null; }
  }

  /** Persist one section. serverPayload goes to /v1/toggles live; localValue is what demo keeps. */
  async function persist(section, serverPayload, localValue) {
    if (isDemo()) {
      lsSet(section, localValue);
      return { ok: true, mode: "local" };
    }
    var r = await postToggles(serverPayload);
    if (r.ok) { lsSet(section, localValue); return { ok: true, mode: "live", toggles: r.toggles }; }
    lsSet(section, localValue);
    return { ok: false, mode: "local", error: r.error };
  }

  function describeResult(r) {
    if (!r) return "";
    if (r.ok && r.mode === "live") return "Saved to Fleet Watch.";
    if (r.ok) return "Saved in this browser (demo).";
    return "Server unreachable (" + (r.error || "error") + ") — kept in this browser.";
  }

  /* ───────────────────────── tiny safe DOM helper ───────────────────────── */

  function h(tag, attrs, kids) {
    var shared = (root && root.fwDocElProps) || (typeof window !== "undefined" && window.fwDocElProps);
    if (typeof shared === "function") return shared(root.document, tag, attrs, kids);
    var el = root.document.createElement(tag);
    if (attrs) {
      Object.keys(attrs).forEach(function (k) {
        var v = attrs[k];
        if (v == null || v === false) return;
        if (k === "class") el.className = v;
        else if (k === "text") el.textContent = String(v);
        else if (k === "on") Object.keys(v).forEach(function (ev) { el.addEventListener(ev, v[ev]); });
        else if (k === "props") Object.keys(v).forEach(function (p) { el[p] = v[p]; });
        else if (k === "data") Object.keys(v).forEach(function (d) { el.dataset[d] = String(v[d]); });
        else if (/^on/i.test(k) || /^(innerhtml|outerhtml|srcdoc)$/i.test(k)) return; // never set via attribute
        else el.setAttribute(k, v === true ? "" : String(v));
      });
    }
    (kids || []).forEach(function (kid) {
      if (kid == null || kid === false) return;
      el.appendChild(typeof kid === "string" ? root.document.createTextNode(kid) : kid);
    });
    return el;
  }
  function clear(el) { while (el.firstChild) el.removeChild(el.firstChild); }

  var STYLE_ID = "fw-wave4-style";
  function ensureStyle() {
    var doc = root.document;
    if (!doc || doc.getElementById(STYLE_ID)) return;
    var css = [
      ".fw4{--fw4-bd:rgba(127,127,127,.38);--fw4-bg:rgba(127,127,127,.10);--fw4-ac:var(--accent,#4f8cff);font:inherit;color:inherit}",
      ".fw4 *{box-sizing:border-box}",
      ".fw4 button,.fw4 input,.fw4 select,.fw4 textarea{font:inherit;color:inherit}",
      ".fw4-btn{padding:6px 12px;border:1px solid var(--fw4-bd);border-radius:8px;background:var(--fw4-bg);cursor:pointer}",
      ".fw4-btn:hover:not(:disabled){border-color:var(--fw4-ac)}",
      ".fw4-btn:disabled{opacity:.5;cursor:not-allowed}",
      ".fw4-btn.fw4-primary{background:var(--fw4-ac);border-color:var(--fw4-ac);color:var(--gem-accent-ink)}",
      ".fw4-btn.fw4-sm{padding:2px 8px;font-size:.85em}",
      ".fw4-btn[aria-pressed=true],.fw4-btn[aria-selected=true]{border-color:var(--fw4-ac);box-shadow:inset 0 0 0 1px var(--fw4-ac)}",
      ".fw4-row{display:flex;flex-wrap:wrap;gap:8px;align-items:center}",
      ".fw4-stack{display:flex;flex-direction:column;gap:10px}",
      ".fw4-input,.fw4-textarea,.fw4-select{width:100%;padding:6px 8px;border:1px solid var(--fw4-bd);border-radius:8px;background:transparent}",
      ".fw4-input.fw4-num{width:84px}",
      ".fw4-textarea{min-height:72px;resize:vertical}",
      ".fw4-code{font-family:ui-monospace,Menlo,Consolas,monospace;font-size:.85em}",
      ".fw4-card{border:1px solid var(--fw4-bd);border-radius:12px;padding:12px;background:var(--fw4-bg)}",
      ".fw4-label{font-size:.8em;opacity:.75}",
      ".fw4-chip{padding:4px 10px;border:1px solid var(--fw4-bd);border-radius:999px;background:transparent;cursor:pointer;font-size:.85em}",
      ".fw4-chip:hover{border-color:var(--fw4-ac)}",
      ".fw4-badge{display:inline-block;min-width:26px;padding:1px 6px;border-radius:999px;background:var(--fw4-ac);color:var(--gem-accent-ink);font-size:.75em;text-align:center}",
      ".fw4-status{font-size:.85em;min-height:1.2em}",
      ".fw4-ok{color:var(--ok)}.fw4-bad{color:var(--bad)}.fw4-warn{color:var(--warn)}",
      ".fw4-pre{margin:0;padding:8px;border:1px solid var(--fw4-bd);border-radius:8px;overflow:auto;max-height:240px;white-space:pre-wrap;word-break:break-word}",
      ".fw4-tabs{display:flex;flex-wrap:wrap;gap:6px}",
      ".fw4-dd{position:relative;display:inline-block;min-width:min(100%,260px);max-width:100%}",
      ".fw4-dd-panel{position:absolute;z-index:50;left:0;right:0;top:calc(100% + 4px);padding:8px;border:1px solid var(--fw4-bd);border-radius:10px;" +
        "background:var(--bg-card);color:var(--ink);box-shadow:0 8px 24px rgba(0,0,0,.25);max-height:340px;overflow:auto}",
      ".fw4-dd-item{display:flex;gap:8px;align-items:center;padding:3px 2px}",
      ".fw4-dd-item label{flex:1;min-width:0;overflow-wrap:anywhere;white-space:normal;cursor:pointer}.fw4-dd-item button{flex:none}",
      ".fw4-seg{display:inline-flex;gap:4px;flex-wrap:wrap}",
      ".fw4-grid{display:grid;grid-template-columns:repeat(auto-fill,minmax(min(100%,280px),1fr));gap:12px}",
      ".fw4-overlay{position:fixed;inset:0;z-index:10000;background:rgba(0,0,0,.55);display:flex;align-items:center;justify-content:center;padding:16px}",
      ".fw4-modal{width:min(820px,100%);max-height:90vh;max-height:calc(100dvh - 32px);overflow:auto;box-sizing:border-box;" +
        "display:flex;flex-direction:column;gap:10px;padding:16px;border:1px solid var(--fw4-bd);border-radius:14px;background:var(--bg-card);color:var(--ink)}",
      ".fw4-script{min-height:4rem;overflow:auto;border:1px solid var(--fw4-bd);border-radius:8px;padding:6px 0;max-height:52vh}",
      ".fw4-line{display:flex;gap:10px;padding:0 10px}",
      ".fw4-line:hover{background:var(--fw4-bg)}",
      ".fw4-ln{width:2.5em;text-align:right;opacity:.5;user-select:none;flex:none}",
      ".fw4-lt{white-space:pre-wrap;word-break:break-all}",
      ".fw4-run-btn{min-height:40px}",
      ".fw4-runout{display:flex;flex-direction:column;gap:8px;padding:10px;border:1px solid var(--fw4-bd);border-radius:8px;background:var(--fw4-bg);max-height:320px;overflow:auto;min-width:0}",
      ".fw4-runout[hidden]{display:none}",
      ".fw4-runstep{display:flex;flex-direction:column;gap:2px;min-width:0}",
      ".fw4-runhead{display:flex;flex-wrap:wrap;gap:4px 8px;align-items:baseline}",
      ".fw4-runcmd{opacity:.75;word-break:break-all}",
      ".fw4-runtext{margin:0;padding-left:1.4em;white-space:pre-wrap;word-break:break-word;opacity:.9}",
      ".fw4-runsum{font-size:.9em;word-break:break-word}",
      "@media (max-width:560px){.fw4-dd{min-width:0;width:100%}}"
    ].join("\n");
    var style = doc.createElement("style");
    style.id = STYLE_ID;
    style.textContent = css;
    (doc.head || doc.documentElement).appendChild(style);
  }

  function copyText(text) {
    try {
      if (root.navigator && root.navigator.clipboard && root.navigator.clipboard.writeText) {
        return root.navigator.clipboard.writeText(text).then(function () { return true; }, function () { return legacyCopy(text); });
      }
    } catch (_) { /* fall through */ }
    return Promise.resolve(legacyCopy(text));
  }
  function legacyCopy(text) {
    try {
      var ta = h("textarea", { "aria-hidden": "true", props: { value: text } });
      ta.style.cssText = "position:fixed;left:-9999px;top:0;opacity:0";
      root.document.body.appendChild(ta);
      ta.select();
      var ok = root.document.execCommand("copy");
      root.document.body.removeChild(ta);
      return !!ok;
    } catch (_) { return false; }
  }

  /* ───────────────────────── shared validation primitives ───────────────────────── */

  var MODEL_RE = /^[A-Za-z0-9][A-Za-z0-9._:\/@+ -]{0,59}$/;
  var ID_RE = /^[A-Za-z0-9][A-Za-z0-9_-]{0,39}$/;
  var CONTROL_RE = /[\x00-\x1f\x7f]/;
  var NAME_MAX = 80;
  var SPEC_MAX = 600;
  var RULES_MAX = 100;
  var CHAIN_MAX = 9; // primary + 8 fallbacks

  // Mirrors the server's secret scan (kept deliberately strict).
  var SECRET_RES = [
    /(^|[^A-Za-z0-9])sk-[A-Za-z0-9_-]{6,}/,
    /(^|[^A-Za-z0-9])(?:ghp|gho|ghs|ghu|ghr)_[A-Za-z0-9]{6,}|github_pat_[A-Za-z0-9_]{6,}/,
    /(^|[^A-Za-z0-9])(?:AKIA|ASIA)[A-Z0-9]{8,}/,
    /\bbearer\s+[A-Za-z0-9._~+\/=-]{8,}/i
  ];
  function containsSecret(value, depth) {
    depth = depth || 0;
    if (depth > 6) return true;
    if (typeof value === "string") return SECRET_RES.some(function (rx) { return rx.test(value); });
    if (Array.isArray(value)) return value.some(function (v) { return containsSecret(v, depth + 1); });
    if (value && typeof value === "object") {
      return Object.keys(value).some(function (k) { return containsSecret(k, depth + 1) || containsSecret(value[k], depth + 1); });
    }
    return false;
  }

  function isObj(v) { return v !== null && typeof v === "object" && !Array.isArray(v); }

  /** Length of json.dumps(value, ensure_ascii=False) (", " and ": " separators) — what the server measures. */
  function pyJsonLength(v) {
    function ser(x) {
      if (x === null || x === undefined) return "null";
      if (typeof x === "string") return JSON.stringify(x);
      if (typeof x === "number" || typeof x === "boolean") return JSON.stringify(x);
      if (Array.isArray(x)) return "[" + x.map(ser).join(", ") + "]";
      return "{" + Object.keys(x).map(function (k) { return JSON.stringify(k) + ": " + ser(x[k]); }).join(", ") + "}";
    }
    return ser(v).length;
  }

  function hashBase36(str) {
    var hsh = 5381;
    for (var i = 0; i < str.length; i++) hsh = ((hsh << 5) + hsh + str.charCodeAt(i)) >>> 0;
    return hsh.toString(36).slice(0, 5);
  }
  function slug(str) {
    var s = String(str).toLowerCase().replace(/[^a-z0-9]+/g, "-").replace(/^-+|-+$/g, "");
    return s || "rule";
  }

  /* ───────────────────────── model catalog ───────────────────────── */

  var MODEL_CATALOG = ["claude-opus", "claude-sonnet", "codex", "gemini-neon",
    "gemini-helium", "gpt-6.3-astra", "claude-fable-5-2", "gemini-hydrogen", "gemini-carbon", "local-bonsai", "ollama", "colab-t4"];

  /* ───────────────────────── rule schemas (deterministic) ───────────────────────── */

  var TABS = [
    { id: "safety", label: "Safety Rule", kind: "rule" },
    { id: "hook", label: "Hook", kind: "hook" },
    { id: "routing", label: "Routing Rule", kind: "policy" },
    { id: "policy", label: "Fleet Policy", kind: "policy" }
  ];
  function tabById(id) { return TABS.filter(function (t) { return t.id === id; })[0] || TABS[0]; }

  var E = function (values, req) { return { t: "enum", v: values, req: !!req }; };
  var S = function (max, req) { return { t: "str", max: max, req: !!req }; };
  var L = function (max, itemMax) { return { t: "strlist", max: max, itemMax: itemMax }; };
  var I = function (min, max) { return { t: "int", min: min, max: max }; };

  var SCHEMAS = {
    safety: {
      action: E(["block", "require_approval", "warn"], true),
      tool: E(["shell", "file", "network", "outbound", "any"], true),
      pattern: S(160),
      paths: L(10, 120),
      message: S(120)
    },
    hook: {
      phase: E(["pre_tool", "post_tool", "on_idle", "session_start"], true),
      trigger: E(["tool_call", "queue_below_floor", "session_start", "session_end", "usage_threshold"], true),
      action: E(["refill_queue", "notify", "run_check", "block", "log"], true),
      floor: I(0, 1000),
      message: S(120)
    },
    routing: {
      task_match: S(80, true),
      models: { t: "models", req: true },
      offload: E(["none", "remote_pool", "local_pool"]),
      priority: I(1, 1000)
    },
    policy: {
      scope: E(["fleet", "provider", "team"], true),
      condition: E(["ram_high", "usage_over_pace", "queue_empty", "outbound_action", "always"], true),
      threshold_pct: I(1, 100),
      action: E(["throttle", "hold_dispatch", "require_approval", "notify"], true)
    }
  };

  function normalizeSpec(tab, spec, errors) {
    var schema = SCHEMAS[tab];
    if (!isObj(spec)) { errors.push("Spec must be a JSON object."); return null; }
    Object.keys(spec).forEach(function (k) {
      if (k !== "type" && !schema[k]) {
        errors.push(containsSecret(k) ? "Unknown field (hidden)." : 'Unknown field "' + String(k).slice(0, 40) + '".');
      }
    });
    if (spec.type !== undefined && spec.type !== tab) errors.push('Spec type must be "' + tab + '".');
    var out = { type: tab };
    Object.keys(schema).forEach(function (key) {
      var def = schema[key];
      var val = spec[key];
      var empty = val === undefined || val === null || val === "" || (Array.isArray(val) && val.length === 0);
      if (empty) { if (def.req) errors.push('"' + key + '" is required.'); return; }
      if (def.t === "enum") {
        var ev = typeof val === "string" ? val.trim().toLowerCase() : "";
        if (def.v.indexOf(ev) < 0) errors.push('"' + key + '" must be one of: ' + def.v.join(", ") + ".");
        else out[key] = ev;
      } else if (def.t === "str") {
        var sv = typeof val === "string" ? val.trim() : null;
        if (sv === null || !sv) errors.push('"' + key + '" must be text.');
        else if (sv.length > def.max) errors.push('"' + key + '" is longer than ' + def.max + " characters.");
        else if (CONTROL_RE.test(sv)) errors.push('"' + key + '" contains control characters.');
        else out[key] = sv;
      } else if (def.t === "strlist") {
        var arr = typeof val === "string" ? val.split(",") : val;
        if (!Array.isArray(arr)) { errors.push('"' + key + '" must be a list of text values.'); return; }
        var seen = {}; var items = []; var bad = false;
        arr.forEach(function (it) {
          if (typeof it !== "string") { bad = true; return; }
          var t = it.trim();
          if (!t) return;
          if (t.length > def.itemMax || CONTROL_RE.test(t)) { bad = true; return; }
          if (!seen[t]) { seen[t] = true; items.push(t); }
        });
        if (bad) errors.push('"' + key + '" has an invalid entry (max ' + def.itemMax + " chars, no control characters).");
        else if (items.length > def.max) errors.push('"' + key + '" allows at most ' + def.max + " entries.");
        else if (items.length) out[key] = items;
      } else if (def.t === "int") {
        var n = typeof val === "string" && /^-?\d+$/.test(val.trim()) ? Number(val.trim()) : val;
        if (typeof n !== "number" || !isFinite(n) || Math.floor(n) !== n || n < def.min || n > def.max) {
          errors.push('"' + key + '" must be a whole number from ' + def.min + " to " + def.max + ".");
        } else out[key] = n;
      } else if (def.t === "models") {
        var ms = Array.isArray(val) ? val : null;
        if (!ms) { errors.push('"' + key + '" must be a list of model names.'); return; }
        var mseen = {}; var chain = []; var mbad = false;
        ms.forEach(function (m) {
          if (typeof m !== "string" || !MODEL_RE.test(m.trim())) { mbad = true; return; }
          var t = m.trim();
          if (!mseen[t]) { mseen[t] = true; chain.push(t); }
        });
        if (mbad) errors.push("Every model name must be 1–60 safe characters (letters, digits, . _ : / @ + - space).");
        else if (chain.length > CHAIN_MAX) errors.push("Model chain is limited to " + CHAIN_MAX + " models.");
        else if (!chain.length) errors.push('"models" needs at least one model.');
        else out[key] = chain;
      }
    });

    if (tab === "safety" && !out.pattern && !out.paths) errors.push("A safety rule needs a pattern or at least one path to match.");
    if (tab === "policy" && (out.condition === "ram_high" || out.condition === "usage_over_pace") && out.threshold_pct === undefined) {
      errors.push('Condition "' + out.condition + '" needs a threshold_pct.');
    }
    return out;
  }

  /**
   * Normalize + validate a draft for a builder tab.
   * draft = { name, enabled?, fail_closed?, spec (object | JSON string) }
   * Returns { ok, errors[], rule, locked } — rule is the exact object persisted to custom_rules.
   * Error messages never echo submitted content, so a rejected secret is never shown back.
   */
  function normalizeRule(tabId, draft) {
    var errors = [];
    var tab = tabById(tabId);
    draft = isObj(draft) ? draft : {};
    var spec = draft.spec;
    if (typeof spec === "string") {
      try { spec = JSON.parse(spec); } catch (_) { spec = null; errors.push("Spec is not valid JSON."); }
    }

    var secretFound = containsSecret(draft.name) || containsSecret(spec);
    if (secretFound) errors.push("Raw secrets (sk-, ghp_, AKIA/ASIA keys, Bearer tokens) are not allowed — reference a secret by name instead.");

    var name = typeof draft.name === "string" ? draft.name.trim() : "";
    if (!name) errors.push("Name is required.");
    else if (name.length > NAME_MAX) errors.push("Name is longer than " + NAME_MAX + " characters.");
    else if (CONTROL_RE.test(name)) errors.push("Name contains control characters.");

    var nspec = spec === null && errors.length ? null : normalizeSpec(tab.id, spec, errors);

    var enabled = draft.enabled === undefined ? true : draft.enabled;
    if (typeof enabled !== "boolean") { errors.push("enabled must be true or false."); enabled = true; }
    var failClosed = draft.fail_closed === undefined ? true : draft.fail_closed;
    if (typeof failClosed !== "boolean") { errors.push("fail_closed must be true or false."); failClosed = true; }

    var locked = tab.id === "safety" || (tab.id === "hook" && nspec && nspec.phase === "pre_tool");
    if (locked && failClosed !== true) errors.push("fail_closed must be true for safety rules and pre-tool hooks.");
    if (locked) failClosed = true;

    if (nspec && pyJsonLength(nspec) > SPEC_MAX) errors.push("Spec is too large (" + SPEC_MAX + " characters max after normalizing).");

    var rule = null;
    if (!errors.length && nspec) {
      var id = (slug(name).slice(0, 32).replace(/-+$/g, "") || "rule") + "-" + hashBase36(tab.id + "|" + name);
      id = id.replace(/^[^A-Za-z0-9]+/, "r").slice(0, 40);
      if (!ID_RE.test(id)) errors.push("Could not derive a safe id from the name.");
      else rule = { id: id, kind: tab.kind, name: name, enabled: enabled, fail_closed: failClosed, spec: nspec };
    }
    return { ok: !errors.length && !!rule, errors: errors, rule: rule, locked: !!locked };
  }

  /* ───────────────────────── starter templates & "Use AI to Create" (low-tier model via opts.aiDraft; deterministic fallback) ───────────────────────── */

  var TEMPLATES = [
    {
      id: "block-force-push", label: "Block Force-Push", tab: "safety",
      intent: "Never allow anyone to force-push to a shared branch.",
      name: "Block force-push",
      spec: { type: "safety", action: "block", tool: "shell", pattern: "git push --force|git push -f", message: "Force-push is blocked fleet-wide." }
    },
    {
      id: "protect-sensitive-paths", label: "Protect Sensitive Paths", tab: "safety",
      intent: "Block any agent from reading or editing env files, SSH keys and credential files.",
      name: "Protect sensitive paths",
      spec: { type: "safety", action: "block", tool: "file", paths: [".env", "**/.ssh/**", "**/credentials*"], message: "Sensitive path access is blocked." }
    },
    {
      id: "auto-refill-floor", label: "Auto-Refill Floor Hook", tab: "hook",
      intent: "When the work queue drops below 3 items while idle, refill it automatically.",
      name: "Auto-refill queue floor",
      spec: { type: "hook", phase: "on_idle", trigger: "queue_below_floor", action: "refill_queue", floor: 3 }
    },
    {
      id: "route-heavy-verify", label: "Route Heavy Verify to Remote Pool", tab: "routing",
      intent: "Send heavy verify and regression sweeps to opus then codex on the remote pool.",
      name: "Route heavy verify to remote pool",
      spec: { type: "routing", task_match: "verify|regression|sweep", models: ["claude-opus", "codex"], offload: "remote_pool", priority: 20 }
    },
    {
      id: "ram-soft-throttle", label: "RAM Soft-Throttle", tab: "policy",
      intent: "When fleet RAM passes 85 percent, throttle new dispatch.",
      name: "RAM soft-throttle",
      spec: { type: "policy", scope: "fleet", condition: "ram_high", threshold_pct: 85, action: "throttle" }
    },
    {
      id: "human-approval-outbound", label: "Require Human Approval for Outbound", tab: "safety",
      intent: "Ask a human to approve anything an agent sends outside the machine.",
      name: "Require approval for outbound",
      spec: { type: "safety", action: "require_approval", tool: "outbound", pattern: "send|post|upload|publish", message: "Outbound actions need human approval." }
    }
  ];

