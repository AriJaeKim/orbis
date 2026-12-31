(function initWaveDEControls() {
  "use strict";

  // ── 1. Wave D: App & Connection card in Settings -> General ──
  const SERVER_URL_KEY = "fw_server_url_override_v1";
  const originTag = document.getElementById("fwCurrentOriginTag");
  const urlInput = document.getElementById("fwServerUrlInput");
  const urlSaveBtn = document.getElementById("fwServerUrlSaveBtn");
  const urlOpenBtn = document.getElementById("fwServerUrlOpenBtn");
  const urlResetBtn = document.getElementById("fwServerUrlResetBtn");
  const checkUpdBtn = document.getElementById("fwCheckUpdatesBtn");
  const reloadBtn = document.getElementById("fwReloadPageBtn");
  const connStatus = document.getElementById("fwAppConnStatus");
  const currentOrigin = (window.location && window.location.origin) ? window.location.origin : "";

  function toast(msg) {
    if (typeof window.showToast === "function") window.showToast(msg);
  }

  function syncAppConnectionCard() {
    if (originTag) originTag.textContent = currentOrigin || "local";
    let saved = "";
    try { saved = localStorage.getItem(SERVER_URL_KEY) || ""; } catch (_) {}
    if (urlOpenBtn) urlOpenBtn.hidden = !saved || saved === currentOrigin;
    if (urlInput) {
      urlInput.placeholder = currentOrigin || "http://127.0.0.1:39180";
      urlInput.value = saved || currentOrigin;
    }
    if (connStatus) {
      connStatus.textContent = saved && saved !== currentOrigin
        ? ("Active: " + currentOrigin + " · Saved override: " + saved)
        : ("Connected: " + (currentOrigin || "same-origin"));
    }
  }

  if (urlOpenBtn && urlInput) {
    urlInput.addEventListener("input", () => { urlOpenBtn.hidden = true; });
    urlOpenBtn.addEventListener("click", () => {
      try {
        const saved = localStorage.getItem(SERVER_URL_KEY);
        if (saved !== urlInput.value) throw Error("Server URL changed. Save again before opening.");
        openServerOrigin(saved);
      } catch (error) { if (connStatus) connStatus.textContent = error.message; }
    });
  }

  if (urlSaveBtn && urlInput) {
    urlSaveBtn.addEventListener("click", () => {
      const raw = urlInput.value.trim();
      try {
        if (raw) localStorage.setItem(SERVER_URL_KEY, serverOrigin(raw));
        else localStorage.removeItem(SERVER_URL_KEY);
      } catch (error) {
        if (connStatus) connStatus.textContent = error.message;
        return;
      }
      syncAppConnectionCard();
      toast(raw ? "Server URL saved" : "Server URL override cleared");
    });
  }

  if (urlResetBtn) {
    urlResetBtn.addEventListener("click", () => {
      try { localStorage.removeItem(SERVER_URL_KEY); } catch (_) {}
      syncAppConnectionCard();
      toast("Server URL reset to current origin");
    });
  }

  if (reloadBtn) {
    reloadBtn.addEventListener("click", () => {
      window.location.reload();
    });
  }

  // Wave C upgrade handles #fwCheckUpdatesBtn (POST /v1/updater/check -> fallback /download/fleet-watch.json) in #fwWaveABCLogoScript.

  syncAppConnectionCard();

  // ── 2. Wave E: Transparent Live JSON Inspector (All 8 Subsystems) ──
  const dlg = document.getElementById("fwJsonInspectorDialog");
  const jiLed = document.getElementById("fwJiLed");
  const jiTitle = document.getElementById("fwJiTitle");
  const jiSourceTag = document.getElementById("fwJiSourceTag");
  const jiTabs = document.getElementById("fwJiTabs");
  const jiPre = document.getElementById("fwJiPre");
  const jiRefreshBtn = document.getElementById("fwJiRefreshBtn");
  const jiCopyBtn = document.getElementById("fwJiCopyBtn");
  const jiCloseBtn = document.getElementById("fwJiCloseBtn");
  const jiFootMeta = document.getElementById("fwJiFootMeta");
  const jiFootTime = document.getElementById("fwJiFootTime");

  const SUBSYSTEMS = [
    { key: "hooks", label: "Hooks", source: "liveData.hooks (/v1/live) + hooks_toggles" },
    { key: "services", label: "Services", source: "liveData.services" },
    { key: "skills", label: "Skills", source: "daemon skills store" },
    { key: "schedules", label: "Schedules", source: "GET /v1/schedules" },
    { key: "rag", label: "RAG JSONs", source: "GET /v1/rag/contents + liveData.rag" },
    { key: "safety", label: "Safety", source: "liveData.safety + local safety toggles" },
    { key: "token_mode", label: "Token Mode", source: "liveData.providers + token_economics" },
    { key: "pace", label: "Pace Controls", source: "liveData.pacing + team_gate + quotas" }
  ];

  let activeSubsystem = "hooks";
  let lastJsonText = "{}";
  let loadSeq = 0;

  const SECRET_KEY_RE = new RegExp(
    "^(password|passwd|secret|authorization|cookie|set-cookie|bearer|private_?key|api_?key|apikey|access_token|refresh_token|" +
    "session_token|client_secret|credential|auth_token|bot_token|webhook_secret|signing_secret)$",
    "i");
  const SECRET_SUFFIX_RE = /(_password|_secret|_private_key|_api_key|_access_token|_refresh_token|_session_token|_credential)$/i;
  const SECRET_VAL_RE = /^(sk-[A-Za-z0-9_-]{12,}|ghp_[A-Za-z0-9]{12,}|gho_[A-Za-z0-9]{12,}|xoxb-[A-Za-z0-9-]{12,}|AIza[0-9A-Za-z_-]{16,}|Bearer\s+\S{10,}|Basic\s+\S{8,})$/;

  function redactValue(val, keyName, seen, depth) {
    if (depth > 10) return "[max-depth]";
    if (keyName && (SECRET_KEY_RE.test(keyName) || SECRET_SUFFIX_RE.test(keyName))) {
      return val == null || val === "" ? val : "[REDACTED]";
    }
    if (typeof val === "string") {
      return SECRET_VAL_RE.test(val.trim()) ? "[REDACTED]" : val;
    }
    if (val == null || typeof val !== "object") return val;
    if (seen.has(val)) return "[Circular]";
    seen.add(val);
    if (Array.isArray(val)) {
      return val.map((item) => redactValue(item, "", seen, depth + 1));
    }
    const out = {};
    Object.keys(val).forEach((k) => {
      out[k] = redactValue(val[k], k, seen, depth + 1);
    });
    return out;
  }

  function redactJson(val) {
    return redactValue(val, "", new WeakSet(), 0);
  }

  async function safeFetchJson(url) {
    try {
      const init = { cache: "no-store", credentials: "same-origin" };
      if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") {
        init.signal = AbortSignal.timeout(4500);
      }
      const res = await fetch(url, init);
      const text = await res.text();
      let parsed = null;
      try { parsed = text ? JSON.parse(text) : null; } catch (_) { parsed = text || null; }
      return { ok: res.ok, status: res.status, data: parsed };
    } catch (err) {
      return { ok: false, status: 0, error: String(err && err.message ? err.message : err) };
    }
  }

  function readSwitchGroup(selector, attr) {
    const out = {};
    document.querySelectorAll(selector).forEach((el) => {
      const k = el.getAttribute(attr);
      if (k) out[k] = el.getAttribute("aria-checked") === "true";
    });
    return out;
  }

  function readLocalJsonStorage(key) {
    try {
      const raw = localStorage.getItem(key);
      if (!raw) return null;
      try { return JSON.parse(raw); } catch (_) { return raw; }
    } catch (_) {
      return null;
    }
  }

  async function collectSubsystemPayload(subKey) {
    const ld = window.liveData || window.__fwLiveSnapshot || null;
    const notes = [];
    const customCfg = readLocalJsonStorage("fw_custom_fleet_configs_v1") || {};
    const customBucket = (k) => (Array.isArray(customCfg[k]) ? customCfg[k] : []);

    if (subKey === "hooks") {
      const needLiveFetch = !(ld && ld.hooks);
      const [liveRes, togglesRes] = await Promise.all([
        needLiveFetch ? safeFetchJson("/v1/live") : Promise.resolve({ ok: true, status: 200, data: ld }),
        safeFetchJson("/v1/toggles")
      ]);
      const liveSnap = (liveRes && liveRes.ok && liveRes.data) ? liveRes.data : ld;
      const hooksData = (liveSnap && liveSnap.hooks) || null;
      const customHooks = customBucket("hooks");
      notes.push("liveData.hooks: " + (hooksData ? "present" : "unavailable"));
      if (needLiveFetch) notes.push("/v1/live: " + (liveRes.ok ? "200" : String(liveRes.status || "err")));
      notes.push("/v1/toggles: " + (togglesRes.ok ? "200" : String(togglesRes.status || "err")));
      if (customHooks.length) notes.push("custom_hooks: " + customHooks.length);
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      return {
        payload: {
          subsystem: "hooks",
          generated_at: (liveSnap && liveSnap.generated_at) || null,
          hooks: hooksData,
          hooks_toggle_endpoint: "POST " + V1_ROUTES.postHookModulesToggle,
          hooks_toggles: (togglesRes.ok && togglesRes.data && togglesRes.data.hooks_toggles) || (liveSnap && liveSnap.toggles && liveSnap.toggles.hooks_toggles) || null,
          dom_hook_switches: readSwitchGroup("[data-hook-key]", "data-hook-key"),
          custom_hooks: customHooks
        },
        notes
      };
    }

    if (subKey === "services") {
      notes.push("liveData.services: " + (ld && ld.services ? "present" : "unavailable"));
      return {
        payload: {
          subsystem: "services",
          generated_at: (ld && ld.generated_at) || null,
          services: (ld && ld.services) || null,
          daemon: (ld && ld.providers && ld.providers.daemon) || null,
          colab: (ld && ld.colab) || null,
          fleet_nodes: (ld && ld.fleet && ld.fleet.nodes) || null
        },
        notes
      };
    }

    if (subKey === "skills") {
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      const res = await safeFetchJson(V1_ROUTES.getSkills);
      notes.push(V1_ROUTES.getSkills + " HTTP " + res.status);
      return { payload: { subsystem: "skills", skills: res.data?.catalog || [],
        local_drafts: customBucket("skills") }, notes };
    }

    if (subKey === "schedules") {
      const v1Res = await safeFetchJson("/v1/schedules");
      const customSchedules = customBucket("schedules");
      notes.push("/v1/schedules: " + (v1Res.ok ? "200" : String(v1Res.status || "err")));
      if (customSchedules.length) notes.push("custom_schedules: " + customSchedules.length);
      return {
        payload: {
          subsystem: "schedules",
          generated_at: (ld && ld.generated_at) || null,
          v1_schedules: v1Res.ok ? v1Res.data : { status: v1Res.status, error: v1Res.error || null },
          fw_schedules: v1Res.ok ? v1Res.data : ((ld && ld.fw_schedules) || null),
          scheduled_tasks: (ld && ld.scheduled_tasks) || null,
          custom_schedules: customSchedules
        },
        notes
      };
    }

    if (subKey === "rag") {
      const v1Rag = await safeFetchJson("/v1/rag/contents");
      const customRag = customBucket("rag");
      notes.push("/v1/rag/contents: " + (v1Rag.ok ? "200" : String(v1Rag.status || "err")));
      if (customRag.length) notes.push("custom_rag_sources: " + customRag.length);
      return {
        payload: {
          subsystem: "rag",
          generated_at: (ld && ld.generated_at) || null,
          live_rag: (ld && ld.rag) || window.__fwLastLiveRag || null,
          local_stores: (ld && ld.local_stores) || null,
          v1_rag_contents: v1Rag.ok ? v1Rag.data : { status: v1Rag.status, error: v1Rag.error || null },
          custom_rag_sources: customRag
        },
        notes
      };
    }

    if (subKey === "safety") {
      const togglesRes = await safeFetchJson("/v1/toggles");
      const tog = (togglesRes.ok && togglesRes.data) || (ld && ld.toggles) || {};
      const customSafety = customBucket("safety");
      notes.push("liveData.safety: " + (ld && ld.safety ? "present" : "derived"));
      notes.push("/v1/toggles: " + (togglesRes.ok ? "200" : String(togglesRes.status || "err")));
      if (customSafety.length) notes.push("custom_safety_rules: " + customSafety.length);
      return {
        payload: {
          subsystem: "safety",
          generated_at: (ld && ld.generated_at) || null,
          live_safety: (ld && ld.safety) || null,
          local_safety_toggles: readSwitchGroup("[data-safety-key]", "data-safety-key"),
          hooks_summary: (ld && ld.hooks) ? {
            enabled: ld.hooks.enabled,
            available: ld.hooks.available,
            selected_count: ld.hooks.selected_count,
            total_count: ld.hooks.total_count,
            modules: ld.hooks.modules
          } : null,
          custom_rules: tog.custom_rules || null,
          custom_safety_rules: customSafety,
          audit_log_recent: (ld && Array.isArray(ld.audit_log)) ? ld.audit_log.slice(-20) : []
        },
        notes
      };
    }

    if (subKey === "token_mode") {
      const togglesRes = await safeFetchJson("/v1/toggles");
      const tog = (togglesRes.ok && togglesRes.data) || (ld && ld.toggles) || {};
      const customPace = customBucket("pace");
      notes.push("liveData.providers: " + (ld && ld.providers ? "present" : "unavailable"));
      notes.push("/v1/toggles: " + (togglesRes.ok ? "200" : String(togglesRes.status || "err")));
      if (customPace.length) notes.push("custom_pace_profiles: " + customPace.length);
      return {
        payload: {
          subsystem: "token_mode",
          generated_at: (ld && ld.generated_at) || null,
          providers: (ld && ld.providers) || null,
          token_economics: (ld && ld.token_economics) || null,
          burn_mode: tog.burn_mode || null,
          burn_goals: tog.burn_goals || (tog.toggles && tog.toggles.burn_goals) || null,
          custom_pace_profiles: customPace,
          maximize_token_mode: {
            master_enabled: document.getElementById("maxuMasterToggle")?.getAttribute("aria-checked") === "true",
            levers: readSwitchGroup("[data-maxu-mod]", "data-maxu-mod"),
            usage_efficiency_levers: readSwitchGroup("[data-usage-lever]", "data-usage-lever"),
            saved_usage_levers: readLocalJsonStorage("fw_usage_eff_levers_v1")
          }
        },
        notes
      };
    }

    // "pace"
    const togglesRes = await safeFetchJson("/v1/toggles");
    const tog = (togglesRes.ok && togglesRes.data) || (ld && ld.toggles) || {};
    const p = (ld && ld.providers) || {};
    const customPace = customBucket("pace");
    notes.push("liveData.pacing: " + (ld && ld.pacing ? "present" : "derived"));
    notes.push("team_gate: " + (ld && ld.team_gate ? "present" : "unavailable"));
    if (customPace.length) notes.push("custom_pace_profiles: " + customPace.length);
    return {
      payload: {
        subsystem: "pace",
        generated_at: (ld && ld.generated_at) || null,
        pacing: (ld && ld.pacing) || null,
        provider_pacing_toggles: tog.provider_pacing || null,
        burn_mode: tog.burn_mode || null,
        burn_goals: tog.burn_goals || (tog.toggles && tog.toggles.burn_goals) || null,
        burn_goal_status: (ld && ld.burn_goal_status) || null,
        team_gate: (ld && ld.team_gate) || null,
        custom_pace_profiles: customPace,
        quota_windows: {
          level: p.level || null,
          claude: p.claude || null,
          codex: p.codex || null,
          gemini: p.gemini || null,
          colab: p.colab || null,
          bonsai: p.bonsai || null,
          ollama: p.ollama || null
        }
      },
      notes
    };
  }

  function renderHighlightedJson(preEl, jsonText) {
    preEl.replaceChildren();
    if (jsonText.length > 160000) {
      preEl.textContent = jsonText;
      return;
    }
    const tokenRe = /("(?:\\u[a-fA-F0-9]{4}|\\[^u]|[^\\"])*"(\s*:)?|\b(?:true|false|null)\b|-?\d+(?:\.\d*)?(?:[eE][+-]?\d+)?)/g;
    let lastIdx = 0;
    let match;
    const frag = document.createDocumentFragment();
    while ((match = tokenRe.exec(jsonText)) !== null) {
      if (match.index > lastIdx) {
        frag.appendChild(document.createTextNode(jsonText.slice(lastIdx, match.index)));
      }
      const tok = match[0];
      const span = document.createElement("span");
      if (tok.startsWith('"')) {
        if (match[2]) {
          span.className = "fw-ji-k";
        } else {
          span.className = "fw-ji-s";
        }
      } else if (tok === "true" || tok === "false" || tok === "null") {
        span.className = "fw-ji-b";
      } else {
        span.className = "fw-ji-n";
      }
      span.textContent = tok;
      frag.appendChild(span);
      lastIdx = tokenRe.lastIndex;
    }
    if (lastIdx < jsonText.length) {
      frag.appendChild(document.createTextNode(jsonText.slice(lastIdx)));
    }
    preEl.appendChild(frag);
  }

  function renderJiTabs() {
    if (!jiTabs) return;
    jiTabs.replaceChildren();
    SUBSYSTEMS.forEach((sub) => {
      const btn = document.createElement("button");
      btn.type = "button";
      btn.className = "fw-ji-tab" + (sub.key === activeSubsystem ? " is-active" : "");
      btn.setAttribute("role", "tab");
      btn.setAttribute("aria-selected", String(sub.key === activeSubsystem));
      btn.textContent = sub.label;
      btn.addEventListener("click", () => loadSubsystemJson(sub.key));
      jiTabs.appendChild(btn);
    });
  }

  async function loadSubsystemJson(subKey) {
    const sub = SUBSYSTEMS.find((s) => s.key === subKey) || SUBSYSTEMS[0];
    activeSubsystem = sub.key;
    const seq = ++loadSeq;

    renderJiTabs();
    if (jiTitle) jiTitle.textContent = "Live JSON · " + sub.label;
    if (jiSourceTag) jiSourceTag.textContent = sub.source;
    if (jiLed) jiLed.className = "led accent";
    if (jiPre) jiPre.textContent = "Loading live redacted JSON for " + sub.label + "…";
    if (jiFootMeta) jiFootMeta.textContent = "Fetching live snapshot…";

    const res = await collectSubsystemPayload(sub.key);
    if (seq !== loadSeq) return;

    const redacted = redactJson(res.payload);
    lastJsonText = JSON.stringify(redacted, null, 2);
    if (jiPre) renderHighlightedJson(jiPre, lastJsonText);
    if (jiLed) jiLed.className = "led ok";
    if (jiFootMeta) jiFootMeta.textContent = "Redacted · " + lastJsonText.length.toLocaleString() + " chars · " + res.notes.join(" | ");
    if (jiFootTime) jiFootTime.textContent = new Date().toLocaleTimeString();
  }

  function openJsonInspector(subKey) {
    const drawer = jiPre?.closest?.('#fwRightDrawer [data-rdrawer-pane="json"]');
    if (!drawer && !dlg) return;
    const target = SUBSYSTEMS.some((s) => s.key === subKey) ? subKey : activeSubsystem;
    if (drawer) {
      if (!window.__fwOpenRightDrawer) return;
      window.__fwOpenRightDrawer("json");
    } else if (!dlg.open) {
      try { dlg.showModal(); } catch (_) { dlg.open = true; }
    }
    loadSubsystemJson(target);
  }

  window.fwOpenJsonInspector = openJsonInspector;

  if (jiRefreshBtn) {
    jiRefreshBtn.addEventListener("click", () => loadSubsystemJson(activeSubsystem));
  }

  if (jiCopyBtn) {
    jiCopyBtn.addEventListener("click", async () => {
      try {
        if (navigator.clipboard && typeof navigator.clipboard.writeText === "function") {
          await navigator.clipboard.writeText(lastJsonText);
        } else {
          const ta = document.createElement("textarea");
          ta.value = lastJsonText;
          ta.style.cssText = "position:fixed;opacity:0;";
          document.body.appendChild(ta);
          ta.select();
          document.execCommand("copy");
          ta.remove();
        }
        toast("Copied " + activeSubsystem + " JSON");
        const prev = jiCopyBtn.textContent;
        jiCopyBtn.textContent = "Copied ✓";
        setTimeout(() => { jiCopyBtn.textContent = prev; }, 1400);
      } catch (_) {
        toast("Copy failed");
      }
    });
  }

  if (jiCloseBtn) {
    jiCloseBtn.addEventListener("click", () => {
      if (jiCloseBtn.closest?.('#fwRightDrawer [data-rdrawer-pane="json"]')) return window.__fwCloseRightDrawer?.();
      if (!dlg) return;
      try { dlg.close(); } catch (_) { dlg.open = false; }
    });
  }
  if (dlg) {
    dlg.addEventListener("click", (ev) => {
      if (ev.target === dlg) {
        try { dlg.close(); } catch (_) { dlg.open = false; }
      }
    });
  }

  // Delegated click handler for all View JSON pills, selector bars, and inline subsystem JSON buttons
  document.addEventListener("click", (ev) => {
    const btn = ev.target && ev.target.closest ? ev.target.closest("[data-json-subsystem]") : null;
    if (!btn) return;
    ev.preventDefault();
    ev.stopPropagation();
    const subKey = btn.getAttribute("data-json-subsystem") || "hooks";
    openJsonInspector(subKey);
  });
})();
