/* Fleet Watch AI routing: every Auto model + effort is derived from the providers the user actually
   connected (subscription, API key, or local LLM). "Use AI to Create" helpers always use the LOW tier.
   Default / Vibe Coders: Auto only (zero clutter). Engineer / Complex / Pro: set per-task model + effort,
   or Auto-Generate from connected providers. DOM is built with createElement/textContent only. */
(function () {
  "use strict";

  const CFG = {
    storageKey: "fw.aiRouting.v1",
    authUrl: document.currentScript.dataset.authUrl,
    promptUrl: document.currentScript.dataset.promptUrl,
    authTtlMs: 60000,
    connectedStatus: "connected",
    manualModes: ["engineer", "complex", "pro"],
    // Priority order when several providers are connected (first connected wins in Auto).
    providerOrder: ["claude", "codex", "gemini", "colab", "qwen4", "bonsai", "ollama"],
    // Model names match the composer MODEL_CATALOG; the server maps them to CLI ids
    // (claude-haiku-5-5, gpt-6-luna, gemini-helium; Colab/Qwen4/Bonsai/Ollama are local/Colab).
    providers: {
      claude: { family: "Claude", label: "Claude", low: "Claude Haiku 5.5", standard: "Claude Sonnet 5.5" },
      codex: { family: "Codex", label: "Codex", low: "GPT-6 Luna", standard: "GPT-6.2 Sol" },
      gemini: { family: "Antigravity", label: "Gemini", low: "Gemini 4 Hydrogen", standard: "Gemini 4 Neon" },
      colab: { family: "Colab", label: "Colab", low: "qwen4-35b-abliterated-ud-iq2-xs", standard: "qwen4-35b-abliterated-ud-iq4-xs" },
      qwen4: { family: "Local", label: "Local", low: "qwen4-35b-abliterated-ud-iq4_xs", standard: "qwen4-35b-abliterated-ud-iq4_xs" },
      bonsai: { family: "Bonsai (Local)", label: "Bonsai (local)", low: "Bonsai 2.5 27B (Local)", standard: "Bonsai 2.5 27B (Local)" },
      ollama: { family: "Ollama", label: "Ollama (local)", low: "Default", standard: "Default" }
    },
    // Only tasks that are actually routed through this helper are listed.
    tasks: [
      { id: "create", label: "Use AI to Create (themes, rules)", tier: "low", effort: "Low" },
      { id: "chat", label: "Prompts & runs (composer, projects)", tier: "standard", effort: "Medium" }
    ],
    efforts: ["Low", "Medium", "High", "XHigh", "Max"],
    noModelValue: "Default"
  };

  let authCache = null;
  let authAt = 0;
  let authPending = null;
  const listeners = new Set();
  function readStore() {
    try {
      const raw = window.localStorage.getItem(CFG.storageKey);
      const j = raw ? JSON.parse(raw) : null;
      if (j && typeof j === "object") return { mode: j.mode === "custom" ? "custom" : "auto", routes: (j.routes && typeof j.routes === "object") ? j.routes : {} };
    } catch (_) {}
    return { mode: "auto", routes: {} };
  }
  function writeStore(st) {
    try { window.localStorage.setItem(CFG.storageKey, JSON.stringify(st)); } catch (_) {}
    notify();
  }
  function notify() { listeners.forEach((fn) => { try { fn(); } catch (_) {} }); }
  window.__fwAiRoutingNotify = notify;
  function currentMode() { return document.documentElement.getAttribute("data-mode") || "default"; }
  function isManualMode() { return CFG.manualModes.includes(currentMode()); }
  function taskById(id) { return CFG.tasks.find((t) => t.id === id) || CFG.tasks[0]; }

  function connectedProviders() {
    const ld = window.liveData || window.__fwLiveSnapshot || null;
    const svcs = (ld && ld.services) || {};
    const provs = (ld && ld.providers) || {};
    return CFG.providerOrder.filter((k) => {
      if (authCache && authCache[k] && authCache[k].status === CFG.connectedStatus) return true;
      if (k === "qwen4") return Boolean(svcs.qwen4_local && svcs.qwen4_local.up);
      if (k === "colab") return Boolean(provs.colab && provs.colab.ok);
      if (k === "bonsai") return Boolean(svcs.bonsai && svcs.bonsai.up);
      if (k === "ollama") return Boolean(svcs.ollama && svcs.ollama.up);
      return false;
    });
  }
  function providerKeyForFamily(family) {
    return CFG.providerOrder.find((k) => CFG.providers[k].family === family) || null;
  }
  function refresh(force) {
    const fresh = authCache && (Date.now() - authAt) < CFG.authTtlMs;
    if (fresh && !force) return Promise.resolve(authCache);
    if (authPending) return authPending;
    authPending = fetch(CFG.authUrl, { cache: "no-store" })
      .then((r) => (r.ok ? r.json() : null))
      .then((j) => {
        if (j && typeof j === "object") { authCache = j; authAt = Date.now(); notify(); }
        return authCache;
      })
      .catch(() => authCache)
      .finally(() => { authPending = null; });
    return authPending;
  }
  function modelsFor(providerKey) {
    const p = CFG.providers[providerKey];
    const cat = window.FW_MODEL_CATALOG;
    const list = (cat && Array.isArray(cat[p.family])) ? cat[p.family].filter((m) => m !== "Auto") : [];
    return list.length ? list : ["Auto"];
  }
  function _isProviderCapped(providerKey) {
    try {
      const live = window.__fwLiveSnapshot || window.FW_LIVE_DATA || null;
      const pv = live && (live.providers || live.usage || live.meters);
      if (!pv) return false;
      const k = String(providerKey || "").toLowerCase();
      const aliases = k === "claude" ? ["claude", "anthropic"] : k === "codex" ? ["codex", "openai"] : [k];
      const checkObj = (obj) => {
        if (!obj || typeof obj !== "object") return false;
        const p = String(obj.pacing || obj.status || "").toLowerCase();
        if (p === "hold" || p === "stop" || p === "exhausted" || p === "rate_limited") return true;
        const u5 = Number(obj.five_hour_pct ?? obj.session_pct ?? obj.pct_5h ?? obj.usage_percent);
        const u7 = Number(obj.weekly_pct ?? obj.pct_7d);
        if (Number.isFinite(u5) && u5 >= 95) return true;
        if (Number.isFinite(u7) && u7 >= 98) return true;
        return false;
      };
      if (Array.isArray(pv)) {
        for (const item of pv) {
          const id = String(item?.provider || item?.id || item?.name || "").toLowerCase();
          if (aliases.some((a) => id.includes(a)) && checkObj(item)) return true;
        }
      } else if (typeof pv === "object") {
        for (const a of aliases) { if (pv[a] && checkObj(pv[a])) return true; }
      }
      // Also check DOM meter pills if snapshot wasn't stashed on window
      const txt = (document.getElementById("maximizeUsageCard")?.textContent || "").toLowerCase();
      if (k === "claude" && (txt.includes("claude") && (txt.includes("waiting 5h reset") || txt.includes("5h 100%")))) return true;
      if (k === "codex" && (txt.includes("codex") && (txt.includes("waiting reset (98%") || txt.includes("waiting reset (100%")))) return true;
    } catch (_) {}
    return false;
  }

  function autoRoute(taskId) {
    const task = taskById(taskId);
    const connected = connectedProviders();
    const pref = task.id === "chat" && typeof window !== "undefined" && typeof window.__fwGetSavedDefaultModel === "function"
      ? String(window.__fwGetSavedDefaultModel() || "").trim() : "";
    if (pref && pref.toLowerCase() !== "auto") {
      const prefKey = connected.find((k) => !_isProviderCapped(k) && modelsFor(k).includes(pref)) || connected.find((k) => modelsFor(k).includes(pref));
      if (prefKey) {
        const p = CFG.providers[prefKey];
        return { task: task.id, provider: prefKey, family: p.family, providerLabel: p.label, model: pref, effort: task.effort, tier: task.tier, source: "custom" };
      }
    }
    const key = connected.find((k) => !_isProviderCapped(k)) || connected[0];
    if (!key) return null;
    const p = CFG.providers[key];
    return { task: task.id, provider: key, family: p.family, providerLabel: p.label, model: p[task.tier], effort: task.effort, tier: task.tier, source: "auto" };
  }

  // Engineer/Complex/Pro with "Set my own" saved → the user's per-task choice (if that provider is still connected).
  function pick(taskId) {
    const task = taskById(taskId);
    const st = readStore();
    const custom = st.routes[task.id];
    if (isManualMode() && st.mode === "custom" && custom && connectedProviders().includes(custom.provider)) {
      const p = CFG.providers[custom.provider];
      const model = modelsFor(custom.provider).includes(custom.model) ? custom.model : p[task.tier];
      const effort = window.fwModelEfforts(p.family,model).includes(custom.effort) ? custom.effort : task.effort;
      return { task: task.id, provider: custom.provider, family: p.family, providerLabel: p.label, model, effort, tier: task.tier, source: "custom" };
    }
    return autoRoute(task.id);
  }
  function requestFields(route) {
    if (!route || route.source !== "custom") return { provider: "auto" };
    const body = { provider: route.family, effort: route.effort };
    if (route.model && route.model !== CFG.noModelValue) body.model = route.model;
    return body;
  }

  async function run(taskId, prompt, extra) {
    await refresh();
    const task = taskById(taskId);
    const route = pick(taskId) || { task: task.id, provider: "auto", family: "auto", providerLabel: "Auto", model: "Auto", effort: task.effort, tier: task.tier, source: "auto" };
    const resp = await fetch(CFG.promptUrl, {
      method: "POST",
      credentials: "same-origin",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify(Object.assign({ prompt }, extra || {}, requestFields(route)))
    });
    const data = await resp.json().catch(() => ({ ok: false, error: resp.ok ? "invalid_response" : ("HTTP " + resp.status) }));
    if (!resp.ok || !data.ok) {
      const e = data && data.error;
      throw new Error((e && typeof e === "object") ? (e.message || e.code || JSON.stringify(e)) : (e || ("HTTP " + resp.status)));
    }
    return { reply: String(data.reply || ""), route, servedBy: data.model || data.provider || route.model, fallbackNote: data.fallback_note || null };
  }
  function extractJson(text) {
    const s = String(text || "");
    const start = s.indexOf("{");
    const end = s.lastIndexOf("}");
    if (start < 0 || end <= start) throw new Error("no_json");
    const j = JSON.parse(s.slice(start, end + 1));
    if (!j || typeof j !== "object" || Array.isArray(j)) throw new Error("bad_json");
    return j;
  }
  async function runJson(taskId, prompt) {
    const res = await run(taskId, prompt + "\n\nReply with ONLY the JSON object. No prose, no code fences.");
    return Object.assign(res, { json: extractJson(res.reply) });
  }
  function describe(route) {
    if (!route) return "Auto · no provider connected yet";
    return route.model + " · " + route.effort + " effort";
  }

  /* ---------- UI ---------- */
  const el = (tag, cls, text) => typeof window !== "undefined" && typeof window.fwElClassText === "function"
    ? window.fwElClassText(tag, cls, text)
    : Object.assign(document.createElement(tag), cls ? { className: cls } : null, text != null ? { textContent: String(text) } : null);
  function connectedSummary() {
    const keys = connectedProviders();
    return keys.length ? keys.map((k) => CFG.providers[k].label).join(", ") : "none detected";
  }

  // Composer + orchestrator target menus: tag manual-only fields; add an Auto line and an Auto-Generate button.
  function mountComposerControls() {
    ["composerFamily", "composerModel", "composerEffort"].forEach((id) => {
      const f = document.getElementById(id);
      const wrap = f && f.closest(".composer-target-field");
      if (wrap) wrap.classList.add("fw-route-manual");
    });
    ["orchTargetFamily", "orchTargetModel", "orchTargetEffortSel"].forEach((id) => {
      const f = document.getElementById(id);
      const wrap = f && f.closest("label");
      if (wrap) wrap.classList.add("fw-route-manual");
    });
    const menuHead = document.querySelector("#composerTargetMenu .composer-target-menu-head");
    if (!menuHead || document.getElementById("fwRouteComposerAuto")) return;
    const autoLine = el("div", "fw-route-auto-line fw-route-simple");
    autoLine.id = "fwRouteComposerAuto";
    autoLine.setAttribute("aria-live", "polite");
    const genRow = el("div", "fw-route-gen-row fw-route-manual-only");
    const genBtn = el("button", "fw-route-btn", "Auto-Generate");
    genBtn.type = "button";
    genBtn.id = "fwRouteComposerGen";
    genBtn.title = "Fill provider, model and effort from your connected providers";
    const genNote = el("span", "fw-route-note", "or set your own below");
    genRow.appendChild(genBtn);
    genRow.appendChild(genNote);
    menuHead.after(autoLine, genRow);
    genBtn.addEventListener("click", async () => {
      await refresh(true);
      const r = autoRoute("chat");
      if (!r) { genNote.textContent = "No connected provider found"; return; }
      const fam = document.getElementById("composerFamily");
      const mod = document.getElementById("composerModel");
      const eff = document.getElementById("composerEffort");
      if (fam) { fam.value = r.family; fam.dispatchEvent(new Event("change", { bubbles: true })); }
      if (mod) { mod.value = r.model; mod.dispatchEvent(new Event("change", { bubbles: true })); }
      if (eff) { eff.value = r.effort; eff.dispatchEvent(new Event("change", { bubbles: true })); }
      genNote.textContent = "Set to " + describe(r) + " (from " + r.providerLabel + ")";
    });
  }
  function renderComposerAuto() {
    const line = document.getElementById("fwRouteComposerAuto");
    if (!line) return;
    const r = autoRoute("chat");
    line.textContent = r
      ? ("Auto: " + describe(r) + " · from your connected " + r.providerLabel)
      : "Auto: waiting for a connected provider";
  }

  // Settings panel: simple modes see one Auto line; manual modes get the choice + per-task table.
  function mountSettingsPanel() {
    const anchor = document.getElementById("settingsDelegationGroup");
    if (!anchor || document.getElementById("fwAiRoutingGroup")) return;
    const grp = el("div", "setting-group");
    grp.id = "fwAiRoutingGroup";
    grp.appendChild(el("div", "setting-group-label", "Model + Effort Routing"));
    const simple = el("div", "fw-route-simple setting-desc");
    simple.id = "fwRouteSimpleLine";
    grp.appendChild(simple);
    const manual = el("div", "fw-route-manual-only");
    const seg = el("div", "fw-route-seg");
    seg.setAttribute("role", "radiogroup");
    seg.setAttribute("aria-label", "Routing choice");
    const autoBtn = el("button", "fw-route-btn", "Auto-Generate");
    const ownBtn = el("button", "fw-route-btn", "Set my own");
    [autoBtn, ownBtn].forEach((b) => { b.type = "button"; b.setAttribute("role", "radio"); seg.appendChild(b); });
    manual.appendChild(seg);
    const note = el("div", "setting-desc");
    note.id = "fwRouteManualNote";
    manual.appendChild(note);
    const table = el("div", "fw-route-table");
    manual.appendChild(table);
    grp.appendChild(manual);
    anchor.before(grp);
    autoBtn.addEventListener("click", async () => {
      await refresh(true);
      const st = readStore();
      st.mode = "auto";
      CFG.tasks.forEach((t) => { const r = autoRoute(t.id); if (r) st.routes[t.id] = { provider: r.provider, model: r.model, effort: r.effort }; });
      writeStore(st);
    });
    ownBtn.addEventListener("click", () => {
      const st = readStore();
      st.mode = "custom";
      CFG.tasks.forEach((t) => {
        if (!st.routes[t.id]) { const r = autoRoute(t.id); if (r) st.routes[t.id] = { provider: r.provider, model: r.model, effort: r.effort }; }
      });
      writeStore(st);
    });

    function renderTable() {
      const st = readStore();
      const custom = st.mode === "custom";
      autoBtn.setAttribute("aria-checked", custom ? "false" : "true");
      ownBtn.setAttribute("aria-checked", custom ? "true" : "false");
      autoBtn.classList.toggle("is-on", !custom);
      ownBtn.classList.toggle("is-on", custom);
      const conn = connectedProviders();
      note.textContent = (custom
        ? "Your per-task choices. Only connected providers are listed."
        : "Auto-Generated from your connected providers. AI-create helpers always use the low tier.")
        + " Connected: " + connectedSummary() + ".";
      table.textContent = "";
      CFG.tasks.forEach((t) => {
        const r = pick(t.id);
        const row = el("div", "fw-route-row");
        row.appendChild(el("div", "fw-route-task", t.label));
        const modelSel = el("select", "tool-select fw-route-select");
        modelSel.setAttribute("aria-label", t.label + " model");
        conn.forEach((k) => {
          modelsFor(k).forEach((m) => {
            const o = el("option", null, CFG.providers[k].label + " · " + m);
            o.value = k + "|" + m;
            modelSel.appendChild(o);
          });
        });
        const effSel = el("select", "tool-select fw-route-select");
        effSel.setAttribute("aria-label", t.label + " effort");
        const refreshEfforts = () => {
          const [key, model] = modelSel.value.split("|");
          effSel.replaceChildren(...(window.fwModelEfforts?.(CFG.providers[key]?.family, model) || ["Auto"]).map(e => new Option(e, e)));
        };
        modelSel.addEventListener("change", refreshEfforts);
        if (r) modelSel.value = r.provider + "|" + r.model;
        if (modelSel.selectedIndex < 0) modelSel.selectedIndex = 0;
        refreshEfforts();
        if (r && Array.from(effSel.options).some(o => o.value === r.effort)) effSel.value = r.effort;
        modelSel.disabled = effSel.disabled = !custom || !conn.length;
        const save = () => {
          const s2 = readStore();
          const [provider, ...rest] = modelSel.value.split("|");
          s2.routes[t.id] = { provider, model: rest.join("|"), effort: effSel.value };
          writeStore(s2);
        };
        modelSel.addEventListener("change", save);
        effSel.addEventListener("change", save);
        row.appendChild(modelSel);
        row.appendChild(effSel);
        table.appendChild(row);
      });
    }

    function renderSimple() {
      const create = autoRoute("create");
      const chat = autoRoute("chat");
      simple.textContent = create
        ? ("Auto. Picks the model and effort from your connected providers (" + connectedSummary() + "). Prompts: "
           + describe(chat) + ". Use AI to Create: " + describe(create) + " (low tier).")
        : "Auto. Connect a subscription, API key or local LLM and Fleet Watch picks the model and effort for you.";
    }
    listeners.add(renderTable); listeners.add(renderSimple);
    renderTable(); renderSimple();
  }

  function init() {
    mountComposerControls(); mountSettingsPanel();
    listeners.add(renderComposerAuto); renderComposerAuto();
    refresh().then(() => { try { window.__syncComposerTargetPill?.(); } catch (_) {} });
    // Re-render when the user switches mode (Default / Vibe / Engineer / Complex / Pro).
    new MutationObserver(notify).observe(document.documentElement, { attributes: true, attributeFilter: ["data-mode"] });
  }

  // Saved routing as plain data, and a validated merge-save (used by the onboarding tour's Settings page).
  function getRouting() { return JSON.parse(JSON.stringify(readStore())); }
  function setRouting(next) {
    const cur = readStore();
    const n = (next && typeof next === "object") ? next : {};
    const mode = (n.mode === "auto" || n.mode === "custom") ? n.mode : cur.mode;
    const routes = Object.assign({}, cur.routes);
    const inRoutes = (n.routes && typeof n.routes === "object") ? n.routes : {};
    CFG.tasks.forEach((task) => {
      const r = inRoutes[task.id];
      if (!r || typeof r !== "object" || !CFG.providers[r.provider]) return;
      const p = CFG.providers[r.provider];
      routes[task.id] = {
        provider: r.provider,
        model: (typeof r.model === "string" && r.model) ? r.model : p[task.tier],
        effort: window.fwModelEfforts(p.family,r.model).includes(r.effort) ? r.effort : task.effort
      };
    });
    writeStore({ mode, routes });
    return getRouting();
  }

  window.__fwAiRoutingNotify = notify;
  window.FW_AI_ROUTING = Object.freeze({
    CFG, refresh, notify, pick, autoRoute, run, runJson, describe, isManualMode, connectedProviders,
    providerKeyForFamily, requestFields, modelsFor, getRouting, setRouting });
  if (document.readyState === "loading") document.addEventListener("DOMContentLoaded", init, { once: true });
  else init();
})();
