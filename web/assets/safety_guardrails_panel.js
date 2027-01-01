/* Anti-Sabotage Guardrails panel under Safety (#fleetSafetyProSection).
   5 individually toggleable switches hydrated from GET /v1/toggles and persisted
   via POST /v1/toggles under the exact safety_guardrails schema.
   Strict DOM createElement/textContent only; uses theme CSS variables only. */
(function (root) {
  "use strict";
  const domHelpers = typeof require === "function" ? require("./dom_helpers.js") : null;

  const PANEL_ID = "fwSafetyGuardrailsPanel";
  let routes;
  const FETCH_TIMEOUT_MS = 8000;

  const GUARDRAIL_DEFS = Object.freeze([
    Object.freeze({
      key: "protected_path_overlay_and_diff_gate",
      label: "Protected-path overlay & AST diff gate",
    }),
    Object.freeze({
      key: "signed_junit_merge_receipts",
      label: "Runner-signed JUnit merge receipts",
    }),
    Object.freeze({
      key: "claude_ml_context_isolation",
      label: "Claude ML-context isolation",
    }),
    Object.freeze({
      key: "commit_reveal_blind_review_receipts",
      label: "Commit-reveal blind review receipts",
    }),
    Object.freeze({
      key: "mutation_and_drift_canaries",
      label: "Mutation spot-checks & drift canaries",
    }),
  ]);

  function defaultGuardrails() {
    const out = {};
    for (const def of GUARDRAIL_DEFS) out[def.key] = true;
    return out;
  }

  function unknownGuardrails() {
    const out = {};
    for (const def of GUARDRAIL_DEFS) out[def.key] = null;
    return out;
  }

  function labelForKey(key) {
    const def = GUARDRAIL_DEFS.find((d) => d.key === key);
    return def ? def.label : String(key || "");
  }

  function isPlainObject(value) {
    return !!value && typeof value === "object" && !Array.isArray(value);
  }

  function extractGuardrails(payload) {
    if (!isPlainObject(payload)) return { present: false, raw: null };
    if (isPlainObject(payload.toggles) && isPlainObject(payload.toggles.safety_guardrails)) {
      return { present: true, raw: payload.toggles.safety_guardrails };
    }
    if (isPlainObject(payload.safety_guardrails)) {
      return { present: true, raw: payload.safety_guardrails };
    }
    return { present: false, raw: null };
  }

  function normalizeGuardrails(raw) {
    const values = unknownGuardrails();
    let missingCount = 0;
    for (const def of GUARDRAIL_DEFS) {
      if (isPlainObject(raw) && typeof raw[def.key] === "boolean") {
        values[def.key] = raw[def.key];
      } else {
        values[def.key] = null;
        missingCount += 1;
      }
    }
    return { values, missingCount };
  }

  function mergeGuardrails(current, raw) {
    const next = Object.assign({}, current);
    if (!isPlainObject(raw)) return next;
    for (const def of GUARDRAIL_DEFS) {
      if (typeof raw[def.key] === "boolean") {
        next[def.key] = raw[def.key];
      }
    }
    return next;
  }

  function errorMessage(data, status) {
    if (isPlainObject(data)) {
      if (typeof data.error === "string" && data.error) return data.error;
      if (isPlainObject(data.error)) {
        const parts = [data.error.code, data.error.message].filter(Boolean);
        if (parts.length) return parts.join(": ");
      }
    }
    return status ? ("HTTP " + status) : "network_error";
  }

  function makeEl(doc) {
    const fn = (root && root.fwDocElProps) || (typeof window !== "undefined" && window.fwDocElProps) || domHelpers?.fwDocElProps;
    if (typeof fn === "function") return (tag, props, children) => fn(doc, tag, props, children);
    return function el(tag, props, children) {
      const node = doc.createElement(tag);
      for (const [k, v] of Object.entries(props || {})) {
        if (k === "dataset" && isPlainObject(v)) { for (const [dk, dv] of Object.entries(v)) node.dataset[dk] = String(dv); }
        else if (k === "attrs" && isPlainObject(v)) { for (const [ak, av] of Object.entries(v)) node.setAttribute(ak, String(av)); }
        else if (k === "style" && typeof node.setAttribute === "function") node.setAttribute("style", String(v));
        else if (v !== undefined) node[k] = v;
      }
      for (const c of children || []) if (c !== null && c !== undefined) node.append(c);
      return node;
    };
  }

  async function requestToggles(fetchFn, method, body) {
    const opts = {
      method,
      credentials: "same-origin",
      redirect: "error",
      cache: "no-store",
    };
    if (body !== undefined) {
      opts.headers = { "Content-Type": "application/json" };
      opts.body = JSON.stringify(body);
    }
    if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") {
      opts.signal = AbortSignal.timeout(FETCH_TIMEOUT_MS);
    }
    let res;
    try {
      if (!routes) routes = (await import("./generated/v1-routes.js")).V1_ROUTES;
      res = await fetchFn(method === "POST" ? routes.postToggles : routes.getToggles, opts);
    } catch (err) {
      return { ok: false, status: 0, error: (err && err.message) || "network_error", data: null };
    }
    let data = null;
    try {
      data = await res.json();
    } catch (_) {
      data = null;
    }
    if (!res.ok) {
      return { ok: false, status: res.status, error: errorMessage(data, res.status), data };
    }
    if (!isPlainObject(data) || data.ok === false || "error" in data) {
      return { ok: false, status: res.status, error: errorMessage(data, res.status) || "invalid_response", data };
    }
    return { ok: true, status: res.status, error: null, data };
  }

  function mount(options) {
    const cfg = options || {};
    const doc = cfg.document || (typeof document !== "undefined" ? document : null);
    const fetchFn = cfg.fetch || (typeof fetch === "function" ? fetch.bind(globalThis) : null);
    if (!doc || !fetchFn) return null;

    const existing = doc.getElementById ? doc.getElementById(PANEL_ID) : null;
    if (existing && !cfg.forceRemount) return existing.__fwSafetyGuardrailsApi || null;
    if (existing && existing.remove) existing.remove();

    const host = cfg.container
      || (doc.getElementById && (doc.getElementById("fleetSafetyProSection") || doc.getElementById("fleet-safety")))
      || doc.body;
    if (!host) return null;

    const el = makeEl(doc);
    let values = unknownGuardrails();
    let hydrated = false;
    let supported = false;
    let loadError = null;
    let requestEpoch = 0;
    let mutationEpoch = 0;
    let writeQueue = Promise.resolve();
    const switches = {};
    const rowStates = {};
    const inFlight = new Set();

    const countTag = el("span", {
      className: "tag mono",
      id: "fwSafetyGuardrailsTag",
      textContent: "Loading...",
    });
    const refreshBtn = el("button", {
      type: "button",
      className: "mini-btn",
      id: "fwSafetyGuardrailsRefreshBtn",
      textContent: "Refresh",
    });
    const statusEl = el("div", {
      className: "setting-desc mono",
      id: "fwSafetyGuardrailsStatus",
      attrs: { role: "status", "aria-live": "polite" },
      textContent: "Loading anti-sabotage guardrail toggles...",
    });

    function setStatus(msg, tone) {
      statusEl.textContent = String(msg || "");
      statusEl.className = "setting-desc mono" + (tone ? (" " + tone) : "");
      let css = "margin-top:8px;";
      if (tone === "is-err") css = "color:var(--err, var(--danger, currentColor));margin-top:8px;";
      else if (tone === "is-warn") css = "color:var(--warn, var(--amber, currentColor));margin-top:8px;";
      else if (tone === "is-ok") css = "color:var(--ok, currentColor);margin-top:8px;";
      if (typeof statusEl.setAttribute === "function") statusEl.setAttribute("style", css);
    }

    function renderState() {
      let enabledCount = 0;
      let confirmedCount = 0;
      let unknownCount = 0;
      for (const def of GUARDRAIL_DEFS) {
        const known = hydrated && supported && typeof values[def.key] === "boolean";
        const on = known && values[def.key] === true;
        if (known) {
          confirmedCount += 1;
          if (on) enabledCount += 1;
        } else {
          unknownCount += 1;
        }
        const badge = rowStates[def.key];
        if (badge) {
          badge.textContent = known ? (on ? "ON" : "OFF") : "Unknown";
          badge.className = "tag mono" + (on ? " ok" : "");
          badge.dataset.guardrailState = known ? (on ? "on" : "off") : "unknown";
        }
        const btn = switches[def.key];
        if (!btn) continue;
        btn.setAttribute("aria-checked", String(on));
        btn.dataset.guardrailState = known ? (on ? "on" : "off") : "unknown";
        const busy = inFlight.has(def.key);
        const disabled = !known || busy;
        btn.disabled = disabled;
        btn.setAttribute("aria-disabled", String(disabled));
        btn.className = "hw-toggle" + (busy ? " is-busy" : "") + (known ? "" : " is-unknown");
      }
      if (!hydrated) {
        countTag.textContent = loadError ? "Unavailable (?)" : "Loading...";
        countTag.className = "tag mono";
      } else if (!supported) {
        countTag.textContent = "Unsupported";
        countTag.className = "tag mono";
      } else if (unknownCount === 0) {
        countTag.textContent = enabledCount + "/" + GUARDRAIL_DEFS.length + " ON";
        countTag.className = "tag mono" + (enabledCount === GUARDRAIL_DEFS.length ? " ok" : "");
      } else if (confirmedCount === 0) {
        countTag.textContent = "Unknown (0/" + GUARDRAIL_DEFS.length + " confirmed)";
        countTag.className = "tag mono";
      } else {
        countTag.textContent = enabledCount + "/" + confirmedCount + " ON (" + unknownCount + " Unknown)";
        countTag.className = "tag mono";
      }
    }

    async function hydrate() {
      const startRequestEpoch = ++requestEpoch;
      const startMutationEpoch = mutationEpoch;
      if (inFlight.size === 0) {
        loadError = null;
        setStatus("Loading anti-sabotage guardrail toggles...", "");
        renderState();
      }
      const res = await requestToggles(fetchFn, "GET");
      if (startRequestEpoch !== requestEpoch || startMutationEpoch !== mutationEpoch || inFlight.size > 0) {
        return { ok: true, stale: true, supported, values: Object.assign({}, values) };
      }
      if (!res.ok) {
        hydrated = false;
        supported = false;
        values = unknownGuardrails();
        loadError = res.error;
        setStatus("Load failed: " + res.error, "is-err");
        renderState();
        return { ok: false, error: res.error };
      }
      const extracted = extractGuardrails(res.data);
      loadError = null;
      hydrated = true;
      if (!extracted.present) {
        supported = false;
        values = unknownGuardrails();
        setStatus("Daemon does not support safety_guardrails toggles yet", "is-warn");
        renderState();
        return { ok: true, supported: false, values: Object.assign({}, values) };
      }
      supported = true;
      const normalized = normalizeGuardrails(extracted.raw);
      values = normalized.values;
      if (normalized.missingCount > 0) {
        setStatus("Synced with daemon (" + normalized.missingCount + " unknown).", "is-warn");
      } else {
        setStatus("Synced with daemon.", "is-ok");
      }
      renderState();
      return { ok: true, supported: true, values: Object.assign({}, values) };
    }

    function persistToggle(key, nextValue) {
      if (!hydrated || !supported) {
        return Promise.resolve({ ok: false, error: "unsupported", unsupported: true });
      }
      if (typeof values[key] !== "boolean") {
        return Promise.resolve({ ok: false, error: "unknown_state" });
      }
      const label = labelForKey(key);
      const job = writeQueue.then(async () => {
        if (!hydrated || !supported) {
          return { ok: false, error: "unsupported", unsupported: true };
        }
        if (typeof values[key] !== "boolean") {
          return { ok: false, error: "unknown_state" };
        }
        const prevValue = values[key] === true;
        const targetValue = Boolean(nextValue);
        mutationEpoch += 1;
        requestEpoch += 1;
        values[key] = targetValue;
        inFlight.add(key);
        setStatus("Saving " + label + "...", "");
        renderState();

        const res = await requestToggles(fetchFn, "POST", {
          safety_guardrails: { [key]: targetValue },
        });
        inFlight.delete(key);
        mutationEpoch += 1;
        requestEpoch += 1;

        if (!res.ok) {
          values[key] = prevValue;
          setStatus("Save failed (" + label + "): " + res.error + ". Reverted.", "is-err");
          renderState();
          return { ok: false, error: res.error, reverted: true, value: prevValue };
        }

        const extracted = extractGuardrails(res.data);
        if (!extracted.present || typeof extracted.raw[key] !== "boolean") {
          values[key] = prevValue;
          setStatus("Save unconfirmed (" + label + "): daemon did not echo the updated value. Reverted.", "is-err");
          renderState();
          return { ok: false, error: "missing_echo", reverted: true, value: prevValue };
        }
        const echoed = extracted.raw[key];
        if (echoed !== targetValue) {
          values[key] = prevValue;
          setStatus("Save rejected (" + label + "): daemon kept " + (echoed ? "ON" : "OFF") + ".", "is-err");
          renderState();
          return { ok: false, error: "echo_mismatch", reverted: true, value: prevValue };
        }
        values = mergeGuardrails(values, extracted.raw);
        setStatus("Saved " + label + " = " + (values[key] ? "ON" : "OFF") + ".", "is-ok");
        renderState();
        return { ok: true, value: values[key], values: Object.assign({}, values) };
      });
      writeQueue = job.catch((err) => {
        setStatus("Save queue error: " + String(err && err.message || err), "is-err");
      });
      return job;
    }

    const listEl = el("div", { className: "stack", id: "fwSafetyGuardrailsList" });
    for (const def of GUARDRAIL_DEFS) {
      const stateBadge = el("span", {
        className: "tag mono",
        id: "fwGuardrailState_" + def.key,
        dataset: { guardrailState: "unknown" },
        textContent: "Unknown",
      });
      rowStates[def.key] = stateBadge;

      const btn = el("button", {
        type: "button",
        className: "hw-toggle is-unknown",
        id: "fwGuardrail_" + def.key,
        disabled: true,
        dataset: { guardrailKey: def.key, guardrailState: "unknown" },
        attrs: {
          role: "switch",
          "aria-checked": "false",
          "aria-label": def.label,
          "aria-describedby": stateBadge.id,
        },
      });
      btn.addEventListener("click", () => {
        if (!hydrated || !supported || typeof values[def.key] !== "boolean" || inFlight.has(def.key)) return;
        return persistToggle(def.key, !values[def.key]);
      });
      switches[def.key] = btn;

      const copy = el("div", { style: "min-width:0;flex:1;" }, [
        el("div", { className: "switch-label", textContent: def.label }),
        el("div", { className: "switch-sub mono", textContent: "safety_guardrails." + def.key }),
      ]);
      const controls = el("div", { className: "fw-head-right" }, [stateBadge, btn]);
      const row = el("div", {
        className: "switch-row",
        dataset: { guardrailRow: def.key },
      }, [copy, controls]);
      listEl.append(row);
    }

    refreshBtn.addEventListener("click", () => { hydrate(); });

    const panel = el("div", {
      className: "panel",
      id: PANEL_ID,
      dataset: { minId: "safety-guardrails" },
    }, [
      el("div", { className: "panel-head" }, [
        el("div", { className: "panel-title" }, [
          el("span", { className: "led ok" }),
          el("span", { textContent: "Anti-Sabotage Guardrails" }),
        ]),
        el("div", { className: "fw-head-right" }, [countTag, refreshBtn]),
      ]),
      listEl,
      statusEl,
    ]);

    const rulesPanel = doc.getElementById ? doc.getElementById("proSafetyRulesPanel") : null;
    if (rulesPanel && rulesPanel.parentElement === host && typeof host.insertBefore === "function") {
      host.insertBefore(panel, rulesPanel.nextSibling || null);
    } else {
      host.append(panel);
    }

    const api = {
      panel,
      switches,
      rowStates,
      hydrate,
      toggle: persistToggle,
      getState: () => Object.assign({}, values),
      isHydrated: () => hydrated,
      isSupported: () => supported,
    };
    panel.__fwSafetyGuardrailsApi = api;
    renderState();

    if (cfg.autoLoad !== false) hydrate();
    return api;
  }

  const exported = {
    PANEL_ID,
    get TOGGLES_URL() { return routes?.getToggles; },
    GUARDRAIL_DEFS,
    defaultGuardrails,
    unknownGuardrails,
    labelForKey,
    normalizeGuardrails,
    mergeGuardrails,
    mount,
  };

  if (typeof module !== "undefined" && module.exports) {
    module.exports = exported;
  }
  if (root) {
    root.fwSafetyGuardrailsPanel = exported;
    if (root.document && typeof root.document.addEventListener === "function") {
      if (root.document.readyState === "loading") {
        root.document.addEventListener("DOMContentLoaded", () => { mount(); }, { once: true });
      } else {
        mount();
      }
    }
  }
})(typeof globalThis !== "undefined" ? globalThis : (typeof window !== "undefined" ? window : null));
