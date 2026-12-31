  function renderProvidersModelsSettings() {
    renderFallbackModels();
    const builtinHost = $("settingsBuiltinProvidersList");
    const customHost = $("settingsCustomProvidersList");
    const countTag = $("settingsProvidersCountTag");
    let enabledCount = apiProfiles.has("Codex API Key") ? 1 : 0;

    if (builtinHost) {
      builtinHost.textContent = "";
      BUILTIN_COMPOSER_PROVIDERS.forEach((provName) => {
        // API enablement is persisted by Quick Connect, never by local preferences.
        if (provName === "Codex API Key") return;
        const isOn = state.enabledProviders[provName] !== false;
        if (isOn) enabledCount++;
        const row = document.createElement("div");
        row.className = "prov-toggle-item" + (isOn ? "" : " is-off");

        const lbl = document.createElement("span");
        lbl.className = "prov-toggle-name";
        lbl.textContent = provName;

        const btn = document.createElement("button");
        btn.type = "button";
        btn.className = "hw-toggle";
        btn.setAttribute("role", "switch");
        btn.setAttribute("aria-checked", String(isOn));
        btn.setAttribute("aria-label", "Toggle " + provName + " provider");
        btn.setAttribute("data-toggle-provider", provName);

        row.appendChild(lbl);
        row.appendChild(btn);
        builtinHost.appendChild(row);
      });
    } else {
      BUILTIN_COMPOSER_PROVIDERS.forEach((p) => { if (p !== "Codex API Key" && state.enabledProviders[p] !== false) enabledCount++; });
    }

    if (customHost) {
      customHost.textContent = "";
      const list = Array.isArray(state.customProviders) ? state.customProviders : [];
      list.forEach((cp) => {
        const row = document.createElement("div");
        row.className = "custom-prov-row";

        const meta = document.createElement("div");
        meta.className = "custom-prov-meta";

        const title = document.createElement("div");
        title.className = "custom-prov-title";
        title.textContent = cp.name + " (device only)";

        const models = document.createElement("div");
        models.className = "custom-prov-models mono";
        models.textContent = (Array.isArray(cp.models) ? cp.models : ["Default"]).join(", ");

        meta.appendChild(title);
        meta.appendChild(models);

        const rmBtn = document.createElement("button");
        rmBtn.type = "button";
        rmBtn.className = "mini-btn";
        rmBtn.textContent = "Remove";
        rmBtn.setAttribute("aria-label", "Remove custom provider " + cp.name);
        rmBtn.setAttribute("data-remove-custom-provider", cp.name);

        row.appendChild(meta);
        row.appendChild(rmBtn);
        customHost.appendChild(row);
      });
    }

    if (countTag) {
      const customCount = Array.isArray(state.customProviders) ? state.customProviders.length : 0;
      countTag.textContent = enabledCount + "/" + BUILTIN_COMPOSER_PROVIDERS.length + " built-in" + (customCount > 0 ? (" · " + customCount + " custom") : "");
    }
  }

  function toggleBuiltinProvider(provName) {
    if (!BUILTIN_COMPOSER_PROVIDERS.includes(provName)) return;
    const nextOn = state.enabledProviders[provName] === false;
    state.enabledProviders[provName] = nextOn;
    const famEl = $("composerFamily");
    const curProv = famEl ? famEl.value : state.composer.provider;
    const nextProv = (!nextOn && curProv === provName) ? "Auto" : curProv;
    const nextModel = (!nextOn && curProv === provName) ? "Auto" : ($("composerModel") ? $("composerModel").value : state.composer.model);
    syncComposerModelCascade(nextProv, nextModel, $("composerEffort") ? $("composerEffort").value : state.composer.effort);
    renderProvidersModelsSettings();
    showToast(provName + (nextOn ? " enabled in Composer & Orbis" : " hidden from Composer & Orbis"));
  }

  function removeCustomProvider(provName) {
    const idx = state.customProviders.findIndex((cp) => cp.name === provName);
    if (idx === -1) return;
    state.customProviders.splice(idx, 1);
    const famEl = $("composerFamily");
    const curProv = famEl ? famEl.value : state.composer.provider;
    const nextProv = curProv === provName ? "Auto" : curProv;
    const nextModel = curProv === provName ? "Auto" : ($("composerModel") ? $("composerModel").value : state.composer.model);
    syncComposerModelCascade(nextProv, nextModel, $("composerEffort") ? $("composerEffort").value : state.composer.effort);
    renderProvidersModelsSettings();
    showToast("Removed custom provider: " + provName);
  }

  function applyShowOrbitThreads(nextVal, opts) {
    state.showOrbitThreads = !!nextVal;
    const stToggle = $("settingsOrbitThreadsToggle");
    if (stToggle) stToggle.setAttribute("aria-checked", String(state.showOrbitThreads));
    const orbBtn = $("orb-btn-threads");
    const orbLed = $("orb-led-threads");
    const orbLbl = $("orb-lbl-threads");
    if (orbBtn) {
      orbBtn.setAttribute("aria-checked", String(state.showOrbitThreads));
      orbBtn.classList.toggle("is-active", state.showOrbitThreads);
    }
    if (orbLed) {
      orbLed.className = "orb-led " + (state.showOrbitThreads ? "is-orbit" : "is-off");
    }
    if (orbLbl) {
      orbLbl.textContent = state.showOrbitThreads ? "Threads: ON" : "Threads: OFF";
    }
    if (orbitEngine && typeof orbitEngine.setShowThreads === "function") {
      orbitEngine.setShowThreads(state.showOrbitThreads);
    }
    if (!(opts && opts.skipSave)) {
      saveLivePrefs();
    }
  }

  function applyMuteOfflineOrbit(nextVal, opts) {
    state.muteOfflineOrbit = !!nextVal;
    const stToggle = $("settingsMuteOfflineOrbitToggle");
    if (stToggle) stToggle.setAttribute("aria-checked", String(state.muteOfflineOrbit));
    if (orbitEngine && typeof orbitEngine.setMuteOffline === "function") {
      orbitEngine.setMuteOffline(state.muteOfflineOrbit);
    }
    if (!(opts && opts.skipSave)) {
      saveLivePrefs();
    }
  }

  function applyShowOrbitLegend(nextVal, opts) {
    state.showOrbitLegend = !!nextVal;
    const legendEl = $("orbStageLegend");
    if (legendEl) {
      legendEl.classList.toggle("is-legend-hidden", !state.showOrbitLegend);
      legendEl.hidden = !state.showOrbitLegend;
    }
    const btn = $("orb-btn-legend");
    if (btn) {
      btn.setAttribute("aria-expanded", String(state.showOrbitLegend));
      btn.classList.toggle("is-active", state.showOrbitLegend);
    }
    if (!(opts && opts.skipSave)) {
      saveLivePrefs();
    }
  }

  function applyOrbitLiveFeedOpen(nextVal) {
    state.orbitLiveFeedOpen = !!nextVal;
    const drawer = $("orbLiveFeedCard");
    if (drawer) {
      drawer.classList.toggle("is-feed-hidden", !state.orbitLiveFeedOpen);
      drawer.hidden = !state.orbitLiveFeedOpen;
    }
    const btn = $("orb-btn-live-feed");
    if (btn) {
      btn.setAttribute("aria-expanded", String(state.orbitLiveFeedOpen));
      btn.classList.toggle("is-active", state.orbitLiveFeedOpen);
    }
  }

  function updateOrbitLegendRings(order) {
    const el = $("orbLegendRings");
    if (!el) return;
    const norm = normalizeOrbitRingOrder(order);
    const slotNames = ["Inner Ring", "Mid Ring", "Outer Ring"];
    let html =
      '<span class="orb-legend-item" title="Your Hub (this computer / local Fleet Watch core)">' +
      '<span class="orb-lg-dot" style="background: var(--orb-accent-gold);"></span>' +
      '<strong>Core</strong> &mdash; Your Hub</span>';
    for (let i = 0; i < 3; i++) {
      const g = ORBIT_RING_GROUPS[norm[i]] || ORBIT_RING_GROUPS[DEFAULT_ORBIT_RING_ORDER[i]];
      html +=
        '<span class="orb-legend-item" data-ring-slot="' + i + '" data-ring-group="' + escapeHtml(g.key) + '" title="' + escapeHtml(g.title) + '">' +
        '<span class="orb-lg-dot" style="background: ' + g.dotColor + ';"></span>' +
        '<strong>' + slotNames[i] + '</strong> &mdash; ' + escapeHtml(g.name) + '</span>';
    }
    el.innerHTML = html;
  }

  function applyOrbitRingOrder(nextOrder, opts) {
    const norm = normalizeOrbitRingOrder(nextOrder);
    state.orbitRingOrder = norm.slice();
    const isDefault = norm.every((k, idx) => k === DEFAULT_ORBIT_RING_ORDER[idx]);
    for (let i = 0; i < 3; i++) {
      const sel = $("settingsOrbitRingSlot" + i);
      const dot = $("settingsOrbitRingDot" + i);
      const g = ORBIT_RING_GROUPS[norm[i]] || ORBIT_RING_GROUPS[DEFAULT_ORBIT_RING_ORDER[i]];
      if (sel && sel.value !== g.key) sel.value = g.key;
      if (dot) dot.style.background = g.dotColor;
    }
    const resetBtn = $("settingsOrbitRingResetBtn");
    if (resetBtn) {
      resetBtn.disabled = isDefault;
      resetBtn.style.opacity = isDefault ? "0.45" : "1";
    }
    updateOrbitLegendRings(norm);
    if (orbitEngine && typeof orbitEngine.setRingOrder === "function") {
      orbitEngine.setRingOrder(norm);
    }
    if (!(opts && opts.skipSave)) {
      saveLivePrefs();
    }
  }

  function getOptionalModuleStats() {
    let active = 0;
    let total = 3; // ragEnabled + flashy + auto-delegation
    if (state.ragEnabled) active++;
    if (state.flashy) active++;
    if (state.delegation.enabled && state.delegation.mode !== "off") active++;
    state.schedules.forEach((s) => { total++; if (s.active) active++; });
    state.plugins.forEach((p) => { total++; if (p.enabled) active++; });
    state.skills.forEach((sk) => { total++; if (sk.enabled) active++; });
    return { active, total };
  }

  function renderUnderTheHoodCard() {
    const card = $("underTheHoodCard");
    if (!card) return;
    const stats = getOptionalModuleStats();
    const isZero = stats.active === 0;
    card.classList.toggle("is-active", isZero);
    $("uthLed").className = "led " + (isZero ? "ok" : "");
    const tag = $("uthStatusTag");
    tag.textContent = isZero ? "Active · Opt-in Only" : "Zero-Opinion Default";
    tag.className = "tag" + (isZero ? " ok" : "");

    const btn = $("underTheHoodBtn");
    btn.textContent = isZero ? "Restore" : "Apply";
    btn.className = "keycap-btn" + (isZero ? " is-ok" : "");
    btn.setAttribute("aria-pressed", String(isZero));

    $("uthModuleCount").textContent = stats.active + " / " + stats.total + " optional modules active";
  }

  function applyUnderTheHood(enable) {
    if (enable) {
      if (!state.uthSnapshot) {
        state.uthSnapshot = {
          ragEnabled: state.ragEnabled,
          flashy: state.flashy,
          delegation: {
            enabled: state.delegation.enabled,
            mode: state.delegation.mode,
            lastActiveMode: state.delegation.lastActiveMode,
            maxStreams: state.delegation.maxStreams
          },
          schedules: state.schedules.map((s) => ({ id: s.id, active: s.active, next: s.next })),
          plugins: state.plugins.map((p) => ({ id: p.id, enabled: p.enabled })),
          skills: state.skills.map((sk) => ({ id: sk.id, enabled: sk.enabled }))
        };
      }
      state.underTheHood = true;
      state.ragEnabled = false;
      $("simpleRagToggle").setAttribute("aria-checked", "false");
      state.delegation.enabled = false;
      state.delegation.mode = "off";
      applyFlashy(false);
      state.schedules.forEach((s) => { s.active = false; s.next = "opt-in"; });
      state.plugins.forEach((p) => { p.enabled = false; });
      state.skills.forEach((sk) => { sk.enabled = false; });
      renderDelegation();
      renderFleet();
      renderOverviewStatus();
      renderUnderTheHoodCard();
      showToast("Under the Hood active — Auto-Delegate set to Off · Single agent");
    } else {
      state.underTheHood = false;
      const snap = state.uthSnapshot;
      if (snap) {
        state.ragEnabled = snap.ragEnabled;
        $("simpleRagToggle").setAttribute("aria-checked", String(snap.ragEnabled));
        if (snap.delegation) {
          state.delegation.enabled = snap.delegation.enabled;
          state.delegation.mode = snap.delegation.mode;
          state.delegation.lastActiveMode = snap.delegation.lastActiveMode;
          state.delegation.maxStreams = snap.delegation.maxStreams;
        }
        applyFlashy(snap.flashy);
        snap.schedules.forEach((saved) => {
          const item = state.schedules.find((s) => s.id === saved.id);
          if (item) { item.active = saved.active; item.next = saved.next; }
        });
        snap.plugins.forEach((saved) => {
          const item = state.plugins.find((p) => p.id === saved.id);
          if (item) item.enabled = saved.enabled;
        });
        snap.skills.forEach((saved) => {
          const item = state.skills.find((sk) => sk.id === saved.id);
          if (item) item.enabled = saved.enabled;
        });
        state.uthSnapshot = null;
      }
      renderDelegation();
      renderFleet();
      renderOverviewStatus();
      renderUnderTheHoodCard();
      showToast("Standard optional modules restored");
    }
  }

  /* ──────────────────────────────────────────────────────────
     ASK CLARIFYING QUESTIONS, AUTO-DELEGATE, MAXIMIZE USAGE
     ────────────────────────────────────────────────────────── */
  function getAskClarify() {
    return !!state.askClarifyByMode[state.mode];
  }

  function setAskClarify(nextVal, silent) {
    state.askClarifyByMode[state.mode] = !!nextVal;
    renderClarifyControl();
    if (!silent) {
      showToast(state.askClarifyByMode[state.mode]
        ? "Ask clarifying questions ON — will ask 2–3 quick questions before editing"
        : "Ask clarifying questions OFF — direct execution");
    }
  }

  function renderClarifyControl() {
    const on = getAskClarify();
    const btn = $("composerClarifyToggle");
    const st = $("composerClarifyState");
    const note = $("composerClarifyNote");
    if (btn && st && note) {
      btn.setAttribute("aria-checked", String(on));
      st.textContent = on ? "ON" : "OFF";
      note.classList.toggle("is-visible", on);
    }
    const advBtn = $("newAdvClarifyToggle");
    if (advBtn) {
      advBtn.setAttribute("aria-checked", String(on));
    }
  }

  function normalizeStreams(value) {
    const raw = String(value ?? "").trim().toLowerCase();
    if (raw === "" || raw === "∞" || raw === "unlimited") return "unlimited";
    if (raw === "auto") return raw;
    const n = Number(raw);
    return Number.isInteger(n) && n >= 1 && n <= 64 ? String(n) : null;
  }

  function syncStreamInput(input, streams) {
    if (!input) return;
    input.placeholder = streams === "auto" ? "Auto" : "∞";
    if (document.activeElement === input) return;
    input.value = streams === "auto" || streams === "unlimited" ? "" : streams;
  }

  function formatStreamsShort(streams) {
    return streams === "unlimited" ? "∞" : streams === "auto" ? "Auto" : streams + "x";
  }

  function formatStreamsLabel(streams) {
    return streams === "unlimited" ? "∞ Unlimited" : streams === "auto" ? "Auto (RAM-gated)" : streams + (String(streams) === "1" ? " stream" : " streams");
  }

  function savePass3State() {
    try {
      const payload = {
        delegation: {
          enabled: !!state.delegation.enabled,
          mode: state.delegation.mode,
          lastActiveMode: state.delegation.lastActiveMode,
          maxStreams: String(state.delegation.maxStreams),
          agentCount: normalizeAgentCount(state.delegation.agentCount)
        },
        hooksEnabled: !!state.hooksEnabled,
        coreConfig: {
          mode: state.coreConfig.mode === "custom" ? "custom" : "bundled",
          endpoint: String(state.coreConfig.endpoint || ""),
          verified: !!state.coreConfig.verified
        },
        encryptionMode: ENCRYPTION_META[state.encryptionMode] ? state.encryptionMode : "keychain"
      };
      window.localStorage.setItem(PASS3_STORAGE_KEY, JSON.stringify(payload));
    } catch (_) {
      // Ignore storage errors in sandboxed/private contexts
    }
  }

  function loadPass3State() {
    try {
      const raw = window.localStorage.getItem(PASS3_STORAGE_KEY);
      if (!raw) return;
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object") return;
      if (parsed.delegation && typeof parsed.delegation === "object") {
        if (DELEGATION_MODES[parsed.delegation.mode]) {
          state.delegation.mode = parsed.delegation.mode;
          state.delegation.enabled = parsed.delegation.mode !== "off" && parsed.delegation.enabled !== false;
        }
        if (DELEGATION_MODES[parsed.delegation.lastActiveMode] && parsed.delegation.lastActiveMode !== "off") {
          state.delegation.lastActiveMode = parsed.delegation.lastActiveMode;
        }
        state.delegation.maxStreams = normalizeStreams(parsed.delegation.maxStreams) ?? "auto";
        if (parsed.delegation.agentCount !== undefined && parsed.delegation.agentCount !== null) {
          state.delegation.agentCount = normalizeAgentCount(parsed.delegation.agentCount);
        }
      }
      if (typeof parsed.hooksEnabled === "boolean") {
        state.hooksEnabled = parsed.hooksEnabled;
      }
      if (parsed.coreConfig && typeof parsed.coreConfig === "object") {
        state.coreConfig.mode = parsed.coreConfig.mode === "custom" ? "custom" : "bundled";
        state.coreConfig.endpoint = typeof parsed.coreConfig.endpoint === "string" ? parsed.coreConfig.endpoint.slice(0, 200) : "";
        state.coreConfig.verified = false; /* a handshake is per session, never restored from storage */
      }
      if (typeof parsed.encryptionMode === "string" && ENCRYPTION_META[parsed.encryptionMode]) {
        state.encryptionMode = parsed.encryptionMode;
      }
    } catch (_) {
      // Ignore corrupt or unavailable localStorage
    }
  }

