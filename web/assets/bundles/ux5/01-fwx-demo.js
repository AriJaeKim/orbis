(function () {
  "use strict";
  const FWX_DEMO = false;
  const $ = (id) => document.getElementById(id);
  const esc = (s) => String(s == null ? "" : s).replace(/[&<>"']/g, (c) => ({ "&": "&amp;", "<": "&lt;", ">": "&gt;", '"': "&quot;", "'": "&#39;" }[c]));
  const store = {
    get(key, fallback) { try { const v = JSON.parse(localStorage.getItem(key)); return v == null ? fallback : v; } catch (_) { return fallback; } },
    set(key, value) { try { localStorage.setItem(key, JSON.stringify(value)); return true; } catch (_) { return false; } }
  };
  const KEYS = {
    subtab: "fw_providers_subtab_v1", quick: "fw_provider_quick_v1", adv: "fw_provider_advanced_v1",
    engine: "fw_engine_settings_v1", histRange: "fw_tok_hist_range_v1"
  };
  function toast(msg) { try { (window.fwToast || window.showToast)?.(msg); } catch (_) {} }
  function clock() { const d = new Date(); return String(d.getHours()).padStart(2, "0") + ":" + String(d.getMinutes()).padStart(2, "0"); }

  /* ── Shared POST /v1/toggles (live only). Never throws; resolves { ok, error }. Debounced per section. ── */
  const quickSaving = {}, togglePending = {}, toggleTimers = {};
  async function getToggles() {
    if (FWX_DEMO) return { ok: false, demo: true, error: "demo" };
    try {
      const url = (typeof window !== "undefined" && window.V1_ROUTES?.getToggles)
        || (await import("/assets/generated/v1-routes.js")).V1_ROUTES.getToggles;
      const res = await fetch(url, { cache: "no-store", credentials: "same-origin" });
      const body = await res.json().catch(() => null);
      if (!res.ok) return { ok: false, status: res.status, error: "HTTP " + res.status };
      return body && typeof body.toggles === "object" ? { ok: true, toggles: body.toggles } : { ok: false, error: "bad_response" };
    } catch (_) { return { ok: false, error: "offline" }; }
  }
  async function postToggles(update) {
    if (FWX_DEMO) return { ok: false, demo: true, error: "demo" };
    try {
      const res = await fetch("/v1/toggles", {
        method: "POST", cache: "no-store", credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify(update)
      });
      const body = await res.json().catch(() => null);
      const why = body && body.error ? " " + String(body.error.message || body.error.code || body.error).slice(0, 160) : "";
      if (!res.ok) return { ok: false, status: res.status, error: "HTTP " + res.status + why };
      return body && body.ok === true ? { ok: true, toggles: body.toggles } : { ok: false, error: why.trim() || "bad_response" };
    } catch (err) {
      return { ok: false, error: "offline" };
    }
  }
  function queueToggles(update) {
    if (FWX_DEMO || !update || typeof update !== "object") return;
    Object.keys(update).forEach((section) => {
      const value = update[section];
      if (section === "fleet_infra" && togglePending[section]) {
        Object.keys(value).forEach((group) => {
          togglePending[section][group] = Object.assign({}, togglePending[section][group], value[group]);
        });
      } else {
        togglePending[section] = section === "fleet_infra" ? JSON.parse(JSON.stringify(value)) : value;
      }
      clearTimeout(toggleTimers[section]);
      toggleTimers[section] = setTimeout(async () => {
        const payload = {}; payload[section] = togglePending[section]; delete togglePending[section];
        const r = await postToggles(payload);
        if (!r.ok) console.info("[FW] /v1/toggles " + section + " kept locally (" + r.error + ")");
      }, 350);
    });
  }

  /* ═════════ 1. PROVIDERS: Quick Connect | Advanced Granularity ═════════ */
  const PROVIDERS = [
    { id: "claude", name: "Claude Code", kind: "cli", login: "claude login", env: "ANTHROPIC_API_KEY", models: ["claude-opus-5-5", "claude-sonnet-5-5", "claude-haiku-5-5", "claude-fable-5-2"] },
    { id: "codex", name: "Codex", kind: "cli", login: "codex login", env: "OPENAI_API_KEY", models: [] },
    { id: "gemini", name: "Gemini", kind: "cli", login: "gemini auth login", env: "GEMINI_API_KEY", optIn: true, models: [] },
    { id: "bonsai", name: "Local Bonsai", kind: "local", endpoint: "http://127.0.0.1:8089", models: [] },
    { id: "ollama", name: "Ollama", kind: "local", endpoint: "http://127.0.0.1:11434", login: "ollama serve", models: [] }
  ];
  const DEMO_AUTH = {
    claude: { installed: true, authenticated: true, auth_method: "cli_oauth", login_cmd: "claude login", status: "connected" },
    codex: { installed: true, authenticated: true, auth_method: "cli_oauth", login_cmd: "codex login", status: "connected" },
    gemini: { installed: true, authenticated: false, auth_method: "none", login_cmd: "gemini auth login", status: "auth_required", opt_in: true },
    bonsai: { status: "connected", latency_ms: 1.4, endpoint: "http://127.0.0.1:8089" },
    ollama: { status: "offline", latency_ms: 1001.2, endpoint: "http://127.0.0.1:11434" }
  };
  const STATUS_VIEW = {
    connected: ["ok", "Connected"], auth_required: ["amber", "Auth required"],
    not_installed: ["danger", "Not installed"], offline: ["danger", "Offline"], unknown: ["", "Unknown"]
  };
  const METHOD_LABEL = { cli_oauth: "CLI OAuth", api_key_env: "API key env var", api_key_file: "API key file", none: "No credentials found" };
  const EFFORTS = ["low", "medium", "high", "xhigh"];
  const PACING = window.ORBIS_PACING_MODES.filter((m) => m.wire !== "normal");
  const MAX_PARALLEL_STREAMS = 64;
  let authState = null;
  let authErr = null;
  const quick = Object.assign({ gemini: false }, store.get(KEYS.quick, {}));
  const adv = store.get(KEYS.adv, {});

  function provAdv(id) {
    const p = PROVIDERS.find((x) => x.id === id);
    return Object.assign({ authMode: p.kind === "local" ? "none" : "cli_oauth", envVar: p.env || "", endpoint: p.endpoint || "", model: "", effort: "medium", streams: "unlimited",
      pacing: "auto" }, adv[id] || {});
  }
  function isOn(p) { return Object.prototype.hasOwnProperty.call(quick, p.id) ? quick[p.id] !== false : !p.optIn; }

  function checkEnvName(raw) {
    const v = String(raw || "").trim();
    if (!v) return { ok: true, value: "" };
    if (/^(sk[-_]|sk-ant|bearer\b|ghp_|gho_|xox[abp]-|AIza)/i.test(v) || /\bbearer\s/i.test(v) || v.length > 64) {
      return { ok: false, msg: "Raw keys are rejected. Enter only the env var NAME (e.g. ANTHROPIC_API_KEY), never the key itself." };
    }
    if (!/^[A-Z][A-Z0-9_]{1,63}$/.test(v)) return { ok: false, msg: "Use an UPPER_SNAKE_CASE env var name (A-Z, 0-9, _)." };
    return { ok: true, value: v };
  }
  function checkEndpoint(raw) {
    const v = String(raw || "").trim();
    if (!v) return { ok: true, value: "" };
    if (v.length > 200 || !/^https?:\/\/[^\s@/]+(\/[^\s]*)?$/i.test(v)) return { ok: false, msg: "Use an http(s):// URL without embedded credentials." };
    return { ok: true, value: v };
  }

  function statusOf(p) {
    if (!authState) return "unknown";
    const s = authState[p.id];
    return s && STATUS_VIEW[s.status] ? s.status : "unknown";
  }
  function metaOf(p) {
    if (!authState) return authErr ? ("Status unavailable (" + authErr + ")") : "Checking…";
    const s = authState[p.id];
    if (!s) return "Not reported";
    if (p.kind === "local") return (s.endpoint || p.endpoint) + (typeof s.latency_ms === "number" ? " · " + s.latency_ms + " ms" : "");
    const bits = [METHOD_LABEL[s.auth_method] || "Unknown auth"];
    if (s.status === "not_installed") bits[0] = "CLI not found on PATH";
    if (p.optIn || s.opt_in) bits.push("opt-in");
    return bits.join(" · ");
  }
  function cmdOf(p) {
    const s = authState && authState[p.id];
    if (p.kind === "cli") return (s && typeof s.login_cmd === "string" && s.login_cmd) || p.login;
    return p.login || provAdv(p.id).endpoint || p.endpoint;
  }

  function apiCards() {
    return Object.values(authState?.providers || {}).filter((p) =>
      p && /^codex_api(?:_[a-z0-9_-]+)?$/.test(p.id) && p.auth_mode === "api_key" && p.display_name);
  }

  function renderApiProfiles() {
    const host = $("fwxCodexApi");
    if (!host) return;
    const profiles = apiCards();
    window.fwSetCodexApiProfiles?.(profiles);
    if (!profiles.length) {
      host.textContent = "Codex API Key · " + (authErr || authState?.codex_api_error ? "Status unavailable" : authState ? "Update the daemon to configure API keys." : "Checking…");
      return;
    }
    const choices = (window.FW_T3_MODEL_CATALOG || []).filter((m) => m.provider === "Codex");
    host.innerHTML = '<datalist id="fwxApiModels">' + choices.map((m) => '<option value="' + esc(m.id) + '">' + esc(m.label) + '</option>').join("") + '</datalist>' +
      profiles.map((p) => {
        const st = STATUS_VIEW[p.status] || STATUS_VIEW.unknown;
        return '<div class="fwx-adv-card fwx-prov-card" data-api-profile="' + esc(p.id) + '">' +
          '<div class="fwx-prov-top"><strong>' + esc(p.display_name) + '</strong>' +
          '<span class="tag mono ' + st[0] + '" data-fwx-status>' + (p.enabled ? esc(st[1]) : "Disabled") + '</span>' +
          '<button type="button" class="hw-toggle" role="switch" aria-label="Enable ' + esc(p.display_name) + '" aria-checked="' + p.enabled + '" data-api-action="toggle"></button></div>' +
          '<div class="setting-desc">Uses API credits separately from your Codex subscription. ' +
          (p.api_key_present ? esc(METHOD_LABEL[p.auth_method]) : "No key found") + '. Test Connection checks local setup only.</div>' +
          '<div class="fwx-adv-grid">' +
          '<label class="fwx-field">Base URL<input class="settings-input" type="url" data-api-url value="' + esc(p.base_url) + '"></label>' +
          '<label class="fwx-field">Default model<input class="settings-input" data-api-model list="fwxApiModels" placeholder="CLI default" value="' + esc(p.models?.[0]) + '"></label>' +
          '<label class="fwx-field">Environment variable<input class="settings-input" data-api-env autocomplete="off" spellcheck="false" value="' + esc(p.api_key_env) + '"></label>' +
          '<label class="fwx-field">API key<input class="settings-input" data-api-key type="password" autocomplete="new-password" spellcheck="false" placeholder="' +
          (p.has_saved_key ? "Saved (leave blank to keep)" : "Enter an API key") + '"></label></div>' +
          '<div class="setting-desc">The OpenAI endpoint checks CODEX_API_KEY then OPENAI_API_KEY by default. For a custom endpoint, enter a ' +
            'dedicated key. Clearing a saved key allows environment fallback.</div>' +
          '<div class="fwx-prov-actions"><button type="button" class="keycap-btn is-accent" data-api-action="save">Save</button>' +
          '<button type="button" class="mini-btn" data-api-action="clear"' + (p.has_saved_key ? "" : " disabled") + '>Clear saved key</button>' +
          '<button type="button" class="mini-btn" data-fwx-test="' + esc(p.id) + '"' + (p.enabled ? "" : " disabled") + '>Test Connection</button></div>' +
          '<span class="fwx-prov-result" data-fwx-result role="status"></span></div>';
      }).join("") +
      '<div class="fwx-prov-actions"><label class="fwx-field">New profile name<input class="settings-input" data-api-name maxlength="48" placeholder="work"></label>' +
      '<button type="button" class="mini-btn" data-api-action="create">Add Codex API Key profile</button></div>';
  }

  async function saveApiProfile(btn) {
    const action = btn.dataset.apiAction;
    const card = btn.closest("[data-api-profile]");
    const p = card && authState?.providers?.[card.dataset.apiProfile];
    const create = action === "create";
    const name = create ? $("fwxCodexApi").querySelector("[data-api-name]").value.trim().toLowerCase() : "";
    if (create && !/^[a-z0-9][a-z0-9_-]*$/.test(name)) {
      toast("Use letters, numbers, hyphens or underscores in the profile name.");
      return;
    }
    if (!create && !p) return;
    const edit = action === "save" || action === "toggle";
    const input = card?.querySelector("[data-api-key]");
    const payload = {
      id: create ? "codex_api_" + name : p.id, create,
      enabled: create ? false : action === "toggle" ? !p.enabled : p.enabled,
      model: edit ? card.querySelector("[data-api-model]").value.trim() : p?.models?.[0] || "",
      base_url: edit ? card.querySelector("[data-api-url]").value.trim() : p?.base_url || "https://api.openai.com/v1",
      api_key_env: edit ? card.querySelector("[data-api-env]").value.trim() : p?.api_key_env || "CODEX_API_KEY",
      clear: action === "clear", api_key: edit ? input.value.trim() : ""
    };
    if (input) input.value = "";
    btn.disabled = true;
    try {
      const res = await fetch("/v1/providers/codex-api", { method: "POST", cache: "no-store", redirect: "error",
        headers: { "Content-Type": "application/json" }, body: JSON.stringify(payload) });
      if (!res.ok) {
        const code = (await res.json().catch(() => null))?.error?.code;
        const messages = { reenter_key_for_new_endpoint: "Re-enter the key or clear it before changing the endpoint.",
          profile_conflict: "That profile already exists. Refresh to edit it.",
          invalid_base_url: "Use HTTPS or a loopback URL without credentials.",
          expected_api_key_variable: "Choose an environment name ending in _API_KEY." };
        toast(messages[code] || "Could not save. Check the URL, model, environment name and key.");
        return;
      }
      await loadAuth();
      toast("Codex API profile saved");
    } catch (_) {
      toast("Could not save the Codex API profile.");
    } finally {
      btn.disabled = false;
    }
  }

  function renderQuick() {
    renderApiProfiles();
    const grid = $("fwxQuickGrid");
    if (!grid) return;
    grid.innerHTML = PROVIDERS.map((p) => {
      const st = STATUS_VIEW[statusOf(p)];
      const on = isOn(p);
      return '<div class="fwx-prov-card" data-prov="' + p.id + '" data-on="' + (on ? 1 : 0) + '">' +
        '<div class="fwx-prov-top"><span class="fwx-prov-name">' + esc(p.name) + (p.optIn ? ' <span class="tag mono">opt-in</span>' : "") + '</span>' +
        '<span class="tag mono ' + st[0] + '" data-fwx-status>' + esc(st[1]) + '</span>' +
        '<button class="hw-toggle" type="button" role="switch" data-fwx-onoff="' + p.id + '" aria-checked="' + on + '"' +
          (quickSaving[p.id] ? " disabled" : "") + ' aria-label="Turn ' + esc(p.name) + ' on or off"></button></div>' +
        '<div class="fwx-prov-meta" data-fwx-meta>' + esc(metaOf(p)) + '</div>' +
        '<div class="fwx-cmd"><code title="' + esc(cmdOf(p)) + '">' + esc(cmdOf(p)) + '</code>' +
        '<button class="mini-btn" type="button" data-fwx-copy="' + p.id + '">Copy</button></div>' +
        '<div class="fwx-prov-actions"><button class="keycap-btn is-accent" type="button" data-fwx-test="' + p.id + '"' + (on ? "" : " disabled") + '>Test Connection</button>' +
        '<span class="fwx-prov-result" data-fwx-result role="status" aria-live="polite"></span></div></div>';
    }).join("");
    const tag = $("fwxQuickTag");
    if (tag) {
      const api = apiCards().filter((p) => p.enabled);
      const connected = authState ? PROVIDERS.filter((p) => statusOf(p) === "connected" && isOn(p)).length + api.filter((p) => p.auth_ready).length : null;
      tag.textContent = connected === null ? (authErr ? "status unavailable" : "checking…") : (connected + "/" + (PROVIDERS.filter(isOn).length + api.length) + " connected");
      tag.className = "tag mono " + (connected === null ? "" : connected > 0 ? "ok" : "amber");
    }
  }

  async function loadAuth() {
    if (FWX_DEMO) { authState = JSON.parse(JSON.stringify(DEMO_AUTH)); authErr = null; renderQuick(); return; }
    try {
      const res = await fetch("/v1/providers/auth", { cache: "no-store" });
      const body = await res.json().catch(() => null);
      if (!res.ok || body?.error) throw new Error(body?.error ? window.fwProviderErrorText(body) : "HTTP " + res.status);
      if (!body || typeof body !== "object") throw new Error("bad response");
      authState = body; authErr = null;
      if ($("fwxProviderUnlock")) $("fwxProviderUnlock").hidden = true;
    } catch (err) {
      authState = null; authErr = String(err && err.message || err);
    }
    renderQuick();
  }

  // Shared by Test Connection and Run as Script: refresh one card's pill + meta without re-rendering the grid.
  function applyCardStatus(id, card, status, latencyMs) {
    const p = PROVIDERS.find((x) => x.id === id);
    if (!p || !card || !authState || !STATUS_VIEW[status]) return;
    authState[id] = Object.assign({}, authState[id], { status });
    if (typeof latencyMs === "number" && p.kind === "local") authState[id].latency_ms = latencyMs;
    const view = STATUS_VIEW[statusOf(p)];
    const pill = card.querySelector("[data-fwx-status]");
    if (pill) { pill.textContent = view[1]; pill.className = "tag mono " + view[0]; }
    const meta = card.querySelector("[data-fwx-meta]");
    if (meta) meta.textContent = metaOf(p);
  }

  async function testProvider(id, btn) {
    const card = btn.closest(".fwx-prov-card");
    const out = card && card.querySelector("[data-fwx-result]");
    btn.disabled = true; btn.textContent = "Testing…";
    if (out) { out.textContent = ""; out.dataset.tone = ""; }
    let r;
    if (FWX_DEMO) {
      await new Promise((ok) => setTimeout(ok, 450));
      const s = DEMO_AUTH[id];
      r = { ok: s.status === "connected", status: s.status, latency_ms: s.status === "connected" ? (id === "bonsai" ? 1.4 : 38.2) : null, message: s.status === "connected" ?
        "Demo connection OK." : "Demo: setup required." };
    } else {
      try {
        const res = await fetch("/v1/providers/test", { method: "POST", cache: "no-store", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ provider: id }) });
        r = await res.json().catch(() => null);
        if (r?.error) throw new Error(window.fwProviderErrorText(r));
        if (!res.ok) throw new Error("HTTP " + res.status + (res.status === 404 ? " · endpoint not on this server build" : ""));
      } catch (err) {
        r = { ok: false, status: null, message: "Test failed: " + (err && err.message || err) };
      }
    }
    if (r && r.status && card?.dataset.apiProfile && authState?.providers?.[id]) {
      const p = authState.providers[id];
      p.status = r.status;
      p.auth_ready = r.ok === true;
      const st = STATUS_VIEW[p.status] || STATUS_VIEW.unknown;
      const pill = card.querySelector("[data-fwx-status]");
      pill.textContent = st[1];
      pill.className = "tag mono " + st[0];
      window.fwSetCodexApiProfiles?.(apiCards());
    } else if (r && r.status) applyCardStatus(id, card, r.status, r.latency_ms);
    btn.disabled = false; btn.textContent = "Test Connection";
    if (out) {
      out.dataset.tone = r && r.ok ? "ok" : "bad";
      out.textContent = (r && r.ok ? "✓ " : "✕ ") +
        (r && r.message ? window.fwProviderErrorText(r.message) : "No response") +
        (r && typeof r.latency_ms === "number" ? " · " + r.latency_ms + " ms" : "");
    }
  }

  function seg(name, options, current, labels) {
    return '<div class="segmented" role="radiogroup" data-fwx-seg="' + name + '">' + options.map((o, i) =>
      '<button class="seg-btn' + (o === current ? " is-active" : "") + '" type="button" role="radio" aria-checked="' + (o === current) + '" data-value="' + o + '">' + esc(labels ?
        labels[i] : o) + '</button>').join("") + '</div>';
  }
  function renderAdv() {
    const list = $("fwxAdvList");
    if (!list) return;
    list.innerHTML = PROVIDERS.map((p) => {
      const a = provAdv(p.id);
      const models = p.models.length ? '<datalist id="fwxModels-' + p.id + '">' + p.models.map((m) => '<option value="' + esc(m) + '">').join("") + "</datalist>" : "";
      const auth = p.id === "codex"
        ? '<div class="fwx-field">CLI OAuth · Configure Codex API Key in Quick Connect.</div>'
        : p.kind === "cli"
        ? '<label class="fwx-field"><span>Auth mode</span>' + seg("authMode", ["cli_oauth", "api_key_env"], a.authMode, ["CLI OAuth", "API Key Env Var"]) + "</label>" +
          '<label class="fwx-field"><span>Env var name (never the key)</span><input class="settings-input mono" type="text" maxlength="64" ' +
            'autocomplete="off" spellcheck="false" data-fwx-adv="envVar" value="' + esc(a.envVar) + '" placeholder="' + esc(p.env) + '"' + (a.authMode === "api_key_env" ? "" :
              " disabled") + '><em class="fwx-field-err" data-fwx-err="envVar"></em></label>'
        : '<label class="fwx-field"><span>Auth mode</span><span class="tag mono" style="align-self:flex-start;text-transform:none;letter-spacing:0;">Local · no auth</span></label>';
      return '<div class="fwx-adv-card" data-prov="' + p.id + '">' +
        '<div class="fwx-prov-top"><span class="fwx-prov-name">' + esc(p.name) + '</span><span class="fwx-adv-saved" data-fwx-saved role="status" aria-live="polite"></span></div>' +
        '<div class="fwx-adv-grid">' + auth +
        '<label class="fwx-field"><span>Custom endpoint</span><input class="settings-input mono" type="url" maxlength="200" autocomplete="off" ' +
          'spellcheck="false" data-fwx-adv="endpoint" value="' + esc(a.endpoint) + '" placeholder="' + esc(p.endpoint || "https://… (default)") +
            '"><em class="fwx-field-err" data-fwx-err="endpoint"></em></label>' +
        '<label class="fwx-field"><span>Default model</span><input class="settings-input mono" type="text" maxlength="80" autocomplete="off" ' +
          'spellcheck="false" data-fwx-adv="model" value="' + esc(a.model) + '" placeholder="Provider default"' + (models ? ' list="fwxModels-' + p.id + '"' : "") + ">" + models + "</label>" +
        '<label class="fwx-field"><span>Reasoning effort</span><select class="tool-select" data-fwx-adv="effort">' + EFFORTS.map((e) => '<option value="' + e + '"' + (e ===
          a.effort ? " selected" : "") + ">" + e + "</option>").join("") + "</select></label>" +
        '<label class="fwx-field"><span>Max parallel streams</span>' +
        '<input class="settings-input mono" type="number" min="1" max="' + MAX_PARALLEL_STREAMS + '" step="1" inputmode="numeric" ' +
        'placeholder="∞ Unlimited" data-fwx-adv="streams" value="' +
        esc(a.streams === "unlimited" || a.streams == null ? "" : a.streams) + '"></label>' +
        '<div class="fwx-field"><span>Pacing override</span>' + seg("pacing", PACING.map((m) => m.wire), a.pacing, PACING.map((m) => m.label)) +
          '<div class="setting-desc" data-fwx-unknown-pacing role="status"></div></div>' +
        "</div></div>";
    }).join("");
    list.querySelectorAll('[data-fwx-seg="pacing"]').forEach((group, index) => {
      const auto = group.querySelector('[data-value="auto"]');
      if (typeof providerHelp === "function") group.previousElementSibling.append(providerHelp("Auto pacing", "pace" + index, auto));
    });
  }
  const PACING_TO_DAEMON = Object.fromEntries(
    window.ORBIS_PACING_MODES.map((m) => [m.wire, m.wire === "auto" ? "normal" : m.wire]));
  const PACING_DEMO = "Demo only (not saved to daemon)";
  const pacingFromDaemon = (raw) => {
    const mode = String(raw ?? "").trim().toLowerCase();
    return !mode || mode === "normal" ? "auto" : mode;
  };
  async function postPacing(id, value) {
    if (FWX_DEMO) return { ok: false, demo: true, msg: PACING_DEMO };
    try {
      const res = await fetch("/v1/providers/pacing-mode", { method: "POST", cache: "no-store", credentials: "same-origin",
        headers: { "Content-Type": "application/json" }, body: JSON.stringify({ provider_id: id, mode: PACING_TO_DAEMON[value] || "normal" }) });
      if (res.ok) return { ok: true };
      const body = await res.json().catch(() => null), code = body && body.error && body.error.code;
      return { ok: false, msg: "Not saved: " + (code ? "the daemon reported " + code : "daemon returned HTTP " + res.status) };
    } catch (_) { return { ok: false, demo: true, msg: PACING_DEMO + ": daemon unreachable" }; }
  }
  function showPacing(root, mode) {
    root.querySelectorAll('[data-fwx-seg="pacing"] .seg-btn').forEach((b) => {
      const on = b.dataset.value === mode;
      if (b.classList.contains("is-active") !== on) b.classList.toggle("is-active", on);
      if (b.getAttribute("aria-checked") !== String(on)) b.setAttribute("aria-checked", String(on));
    });
    const unknown = root.querySelector("[data-fwx-unknown-pacing]");
    const label = PACING_TO_DAEMON[mode] ? "" : "Saved mode: " + mode;
    if (unknown && unknown.textContent !== label) unknown.textContent = label;
  }
  const pacingSeq = {}, pacingDone = {}, pacingPend = {}; let pacingEpoch = 0, pacingSaves = 0;
  async function hydratePacing() {
    if (FWX_DEMO || pacingSaves) return;
    const epoch = pacingEpoch; try {
      const res = await fetch("/v1/status", { cache: "no-store", credentials: "same-origin" }), status = res.ok ? (await res.json()).status : null;
      if (!status || typeof status !== "object" || epoch !== pacingEpoch || pacingSaves) return;
      const modes = status.provider_pacing_modes && typeof status.provider_pacing_modes === "object" ? status.provider_pacing_modes : {};
      let changed = false;
      PROVIDERS.forEach((p) => {
        const web = pacingFromDaemon(modes[p.id]);
        if (provAdv(p.id).pacing !== web) { adv[p.id] = Object.assign(provAdv(p.id), { pacing: web }); changed = true; }
      });
      if (changed) store.set(KEYS.adv, adv);
      const list = $("fwxAdvList"); PROVIDERS.forEach((p) => { const c = list && list.querySelector('[data-prov="' + p.id + '"]'); if (c) showPacing(c, provAdv(p.id).pacing); });
    } catch (_) {}
  }
  async function hydrateProviderStreams() {
    if (FWX_DEMO) return;
    try {
      // Reuse the same startup snapshot as the Engine settings.
      const settings = await window.fwUxW2.serverToggles();
      if (!settings) return;
      const providers = settings.provider_granularity ?? {};
      for (const { id } of PROVIDERS) {
        const input = $("fwxAdvList")?.querySelector('[data-prov="' + id + '"] [data-fwx-adv="streams"]');
        if (!input || input.dataset.edited || input === document.activeElement) continue;
        const n = providers[id]?.stream_limit;
        const streams = Number.isSafeInteger(n) && n >= 1 ? n : "unlimited";
        adv[id] = Object.assign(provAdv(id), { streams });
        input.value = streams === "unlimited" ? "" : String(streams);
      }
    } catch (_) { /* Keep the locally cached limits while offline. */ }
  }
  async function saveAdv(id, patch, card) {
    const flag = card && card.querySelector("[data-fwx-saved]"), say = (t) => { if (flag) flag.textContent = t; };
    if (Object.prototype.hasOwnProperty.call(patch, "pacing")) {
      const seq = pacingSeq[id] = (pacingSeq[id] || 0) + 1; say("Saving pacing…");
      pacingSaves++; pacingEpoch++; pacingPend[id] = (pacingPend[id] || 0) + 1;
      const r = await postPacing(id, patch.pacing).finally(() => { pacingSaves--; pacingEpoch++; pacingPend[id]--; });
      if (r.ok && seq > (pacingDone[id] || 0)) { pacingDone[id] = seq; adv[id] = Object.assign(provAdv(id), { pacing: patch.pacing }); store.set(KEYS.adv, adv); }
      if (seq === pacingSeq[id]) say(r.ok ? "✓ Pacing saved to daemon " + clock() : "⚠ " + r.msg);
      if (card && !pacingPend[id]) showPacing(card, provAdv(id).pacing);
      return;
    }
    adv[id] = Object.assign(provAdv(id), patch);
    const localOk = store.set(KEYS.adv, adv);
    if (FWX_DEMO) { say(localOk ? "Saved locally (demo)" : "Save failed"); return; }
    const names = { authMode: "auth_mode", envVar: "env_var_name", streams: "stream_limit" };
    const update = Object.fromEntries(Object.entries(patch).map(([key, value]) =>
      [names[key] || key, key === "streams" && value === "unlimited" ? null : value]));
    say("Saving to daemon…");
    try {
      const r = await fetch("/v1/toggles", {
        method: "PATCH",
        credentials: "same-origin",
        headers: { "Content-Type": "application/json" },
        body: JSON.stringify({ provider_granularity: { [id]: update } })
      });
      say(r.ok ? "✓ Saved to daemon " + clock() : (localOk ? "Saved locally (daemon HTTP " + r.status + ")" : "Save failed"));
    } catch (_) {
      say(localOk ? "Saved locally (daemon offline)" : "Not saved (storage blocked)");
    }
  }
