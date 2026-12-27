  // Static placeholders and subsequent overview refreshes share these nodes.
  // Keep unknown readings neutral even when a renderer only updates their text.
  function watchPendingFleetReadings(doc) {
    const pending = /loading|syncing|connecting|unknown|unavailable|^—|^live$|\?/i;
    const targets = [
      ["dfhSummaryTag", "dfhStatusLed"], ["dfhDevicesCountTag"], ["dfhPendingCountTag"],
      ["obPillarDevicesTag"], ["obPillarAgentsTag"], ["obPillarReviewsTag"],
      ["simpleStatusSentence", "simpleStatusLed"], ["timelineQuotaSummaryPill"], ["timelineMaxUsageBadge"],
      ["timelineQuotaSummarySub"],
      ["kpiRamSub", "kpiRamLed"], ["kpiPrsSub", "kpiPrsLed"], ["kpiRagSub", "kpiRagLed"],
    ];
    for (const [id, ledId] of targets) {
      const el = doc.getElementById(id);
      if (!el?.classList) continue;
      const neutralize = () => {
        if (id === "timelineQuotaSummarySub") {
          // The legacy overview refresh can rewrite the summary independently.
          const text = el.textContent.replace(/ \(~[\d.]+%(?: baseline)?\)/g, "");
          if (text !== el.textContent) el.textContent = text;
          return;
        }
        if (!pending.test(el.textContent.trim()) && !/\bHOLD\b/.test(el.textContent)) return;
        if (el.classList.contains("ok")) el.classList.remove("ok");
        if (ledId) doc.getElementById(ledId)?.classList.remove("ok");
        if (id.startsWith("obPillar") && el.textContent === "Live") el.textContent = "Checking…";
      };
      neutralize();
      if (doc.defaultView?.MutationObserver) {
        new doc.defaultView.MutationObserver(neutralize).observe(el, {
          childList: true, characterData: true, subtree: true, attributes: true, attributeFilter: ["class"],
        });
      }
    }
  }
  if (typeof document !== "undefined" && document.getElementById) watchPendingFleetReadings(document);

  function storeStatus(store) {
    if (store.available === false) return { tone: "danger", text: "MISSING" };
    if (store.available !== true || !Number.isFinite(store.age_s) || store.age_s < 0) {
      return { tone: "", text: "UNKNOWN" };
    }
    return store.age_s < 180 ? { tone: "ok", text: "LIVE" } : { tone: "amber", text: "STALE" };
  }

  function renderFleet(force) {
    const mEl = $("fleet-machines");
    const rawStores = (liveData && Array.isArray(liveData.local_stores)) ? liveData.local_stores : [];
    const fleetFp = state.mode + "|" + state.fleetSub + "|" + fwSliceFingerprint({
      machines: state.machines,
      stores: rawStores.map((st) => ({
        name: st.name,
        desc: st.desc,
        status: storeStatus(st).text,
        bytes: st.bytes,
        ageLabel: Number.isFinite(st.age_s) ? fmtDurShort(st.age_s) : "unknown"
      })),
      schedules: state.schedules,
      plugins: state.plugins,
      skills: state.skills
    });
    if (!force && liveRenderFp.fleet === fleetFp && mEl && mEl.childElementCount > 0) {
      return;
    }
    liveRenderFp.fleet = fleetFp;
    if (mEl) {
      mEl.innerHTML = "";
      if (state.machines.length === 0) {
        mEl.innerHTML = '<div class="live-empty-note">Loading live Tailscale peers from /v1/live…</div>';
      } else {
        state.machines.forEach((m) => {
          mEl.appendChild(buildMachineSwipeCard(m, { simple: false }));
        });
        wireMachineToggleButtons(mEl);
      }
    }

    const simpleMEl = $("simpleFleetMachines");
    if (simpleMEl) {
      simpleMEl.innerHTML = "";
      if (state.machines.length === 0) {
        simpleMEl.innerHTML = '<div class="live-empty-note">Loading live devices…</div>';
      } else {
        state.machines.forEach((m) => {
          simpleMEl.appendChild(buildMachineSwipeCard(m, { simple: true }));
        });
        wireMachineToggleButtons(simpleMEl);
      }
    }
    if (typeof applyMinimizedState === "function") {
      if (mEl) applyMinimizedState(mEl);
      if (simpleMEl) applyMinimizedState(simpleMEl);
    }

    // Stores (#fleet-rag) — 100% real local files from fw-daemon
    const rEl = $("fleetStoresList") || $("fleet-rag");
    if (rEl) {
      const stores = (liveData && Array.isArray(liveData.local_stores)) ? liveData.local_stores : [];
      if (stores.length === 0) {
        rEl.innerHTML = '<div class="live-empty-note">Loading local telemetry stores…</div>';
      } else {
        rEl.innerHTML =
          '<div class="list-row fw-section-head">' +
            '<div class="list-row-main">' +
              '<div class="list-row-title"><span>Local Telemetry Stores (Read-Only)</span></div>' +
              '<div class="list-row-sub">' + stores.filter((s) => storeStatus(s).text === "LIVE").length + ' / ' + stores.length + ' local files live on this host</div>' +
            '</div>' +
            '<button class="mini-btn is-accent" type="button" id="fleetReindexBtn">Refresh</button>' +
          '</div>' +
          stores.map((st) =>
            '<div class="list-row">' +
              '<div class="list-row-main">' +
                '<div class="list-row-title"><span class="mono">' + escapeHtml(st.name) + '</span></div>' +
                '<div class="list-row-sub">' + escapeHtml(st.desc) +
                  (storeStatus(st).text === "UNKNOWN" ? " · unknown" :
                    st.available ? (' · ' + fmtBytes(st.bytes) + ' · age ' + fmtDurShort(st.age_s)) : ' · missing') + '</div>' +
              '</div>' +
              '<span class="tag ' + storeStatus(st).tone + '">' + storeStatus(st).text + '</span>' +
            '</div>'
          ).join("");
        if ($("fleetReindexBtn")) {
          $("fleetReindexBtn").addEventListener("click", () => fetchLive(true));
        }
      }
    }

    // Schedules (100% real daemon & collector intervals, read-only)
    const sEl = $("fleet-schedules");
    if (sEl) {
      const keepSchedCard = $("fwW4Sched");
      if (keepSchedCard && keepSchedCard.parentElement === sEl) sEl.removeChild(keepSchedCard);
      sEl.innerHTML = "";
      if (!keepSchedCard) {
        const sHead = document.createElement("div");
        sHead.className = "list-row fw-section-head";
        sHead.innerHTML =
          '<div class="list-row-main"><div class="list-row-title"><span>Schedules</span></div><div class="list-row-sub">Daemon intervals &amp; scheduled jobs</div></div>' +
          '<div class="fw-head-right">' +
            '<button class="mini-btn fw-json-mini-btn" type="button" data-json-subsystem="schedules" title="View Schedules JSON">JSON</button>' +
            '<button class="mini-btn is-accent fw-cfg-add-btn" id="fwAddCustomScheduleBtn" type="button" data-custom-config-add="schedules" ' +
              'title="Create a custom schedule">+ New Custom Schedule</button>' +
          '</div>';
        sEl.appendChild(sHead);
      }
      if (keepSchedCard) {
        keepSchedCard.style.marginTop = "0";
        sEl.appendChild(keepSchedCard);
      } else {
        const customSchedHost = document.createElement("div");
        customSchedHost.className = "fw-custom-cfg-section";
        customSchedHost.setAttribute("data-custom-config-list", "schedules");
        sEl.appendChild(customSchedHost);
      }
    }

    // Services & Hooks (#fleet-plugins, read-only)
    const pEl = $("fleet-plugins");
    if (pEl) {
      pEl.innerHTML = "";
      const pHead = document.createElement("div");
      pHead.className = "list-row fw-section-head";
      pHead.innerHTML =
        '<div class="list-row-main"><div class="list-row-title"><span>Services &amp; Hooks</span></div><div class="list-row-sub">Live daemons, TCP probes &amp; hook modules</div></div>' +
        '<div class="fw-head-right">' +
          '<button class="mini-btn fw-json-mini-btn" type="button" data-json-subsystem="services" title="View Services JSON">JSON</button>' +
          '<button class="mini-btn is-accent fw-cfg-add-btn" type="button" data-custom-config-add="hooks" title="Create a custom hook">+ New Custom Hook</button>' +
        '</div>';
      pEl.appendChild(pHead);
      state.schedules.forEach((sc) => {
        const row = document.createElement("div");
        row.className = "list-row";
        row.innerHTML =
          '<div class="list-row-main">' +
            '<div class="list-row-title"><span>' + escapeHtml(sc.name) + '</span></div>' +
            '<div class="list-row-sub mono">' + escapeHtml(sc.cron) + ' · ' + escapeHtml(sc.next) + '</div>' +
          '</div>' +
          '<span class="tag ' + (sc.active === true ? "ok" : "") + ' mono">' + (sc.active === true ? "ACTIVE" : sc.active === false ? "IDLE" : "UNKNOWN") + '</span>';
        pEl.appendChild(row);
      });
      state.plugins.forEach((pl) => {
        const row = document.createElement("div");
        row.className = "list-row";
        row.innerHTML =
          '<div class="list-row-main">' +
            '<div class="list-row-title"><span class="mono">' + escapeHtml(pl.name) + '</span></div>' +
            '<div class="list-row-sub">' + escapeHtml(pl.desc) + '</div>' +
          '</div>' +
          '<span class="tag mono">' + (pl.guard
            ? (pl.enabled ? "Selected" : "Unselected")
            : (pl.enabled ? "UP" : "OFF")) + '</span>';
        pEl.appendChild(row);
      });
    }

    // Skills preferences and discovery come from /v1/skills.
    const skEl = $("fleet-skills");
    if (skEl) {
      skEl.innerHTML = "";
      const skHead = document.createElement("div");
      skHead.className = "list-row fw-section-head";
      skHead.innerHTML =
        '<div class="list-row-main"><div class="list-row-title"><span>Shared Skills</span></div></div>' +
        '<div class="fw-head-right">' +
          '<button class="mini-btn" type="button" id="fwSkillsRefresh">Refresh</button>' +
          '<button class="mini-btn fw-json-mini-btn" type="button" data-json-subsystem="skills" title="View Skills JSON">JSON</button>' +
          '<button class="mini-btn is-accent fw-cfg-add-btn" id="fwAddCustomSkillBtn" type="button" data-custom-config-add="skills" title="Create a custom agent skill">+ New Custom Skill</button>' +
        '</div>';
      skEl.appendChild(skHead);
      skHead.querySelector("#fwSkillsRefresh").addEventListener("click", () => window.fwRefreshSkills?.());
      const installed = document.createElement("div");
      installed.id = "fwSharedSkills";
      skEl.appendChild(installed);
      const customSkillsHost = document.createElement("div");
      customSkillsHost.className = "fw-custom-cfg-section";
      customSkillsHost.setAttribute("data-custom-config-list", "skills");
      skEl.appendChild(customSkillsHost);
    }
    if (typeof window.__fwRenderCustomConfigs === "function") {
      try { window.__fwRenderCustomConfigs(); } catch (_) {}
    }
  }

  /* ──────────────────────────────────────────────────────────
     RAG LIVE RETRIEVAL VISUALIZER
     ────────────────────────────────────────────────────────── */
  let ragAnimTimers = [];

  function renderRagPreset(preset) {
    $("ragQueryText").textContent = 'query: "' + preset.query + '"';
    $("ragLatencyTag").textContent = preset.latency;
    $("ragStage3Stat").textContent = preset.hit;
    $("ragTokenSummary").textContent = preset.tokens;
    $("ragBarSeg").style.width = preset.barPct + "%";

    const list = $("ragChunksList");
    list.innerHTML = "";
    preset.chunks.forEach((ch) => {
      const row = document.createElement("div");
      row.className = "rag-chunk";
      row.innerHTML =
        '<span class="rag-chunk-path">' + escapeHtml(ch.path) + '</span>' +
        '<span class="rag-chunk-meta"><span>' + escapeHtml(ch.kind) + '</span>' +
        '<span class="rag-score">' + escapeHtml(ch.score) + '</span><span>' + escapeHtml(ch.tok) + '</span></span>';
      list.appendChild(row);
    });
  }

  function triggerRagTrace(customQuery) {
    ragAnimTimers.forEach((t) => clearTimeout(t));
    ragAnimTimers = [];

    const base = state.ragPresets[state.ragQueryIdx % state.ragPresets.length];
    const active = customQuery
      ? Object.assign({}, base, { query: customQuery.slice(0, 48) })
      : base;
    renderRagPreset(active);

    const s1 = $("ragStage1"), s2 = $("ragStage2"), s3 = $("ragStage3");
    [s1, s2, s3].forEach((el) => el.classList.remove("is-hot"));
    s1.classList.add("is-hot");

    ragAnimTimers.push(setTimeout(() => {
      s1.classList.remove("is-hot");
      s2.classList.add("is-hot");
    }, 320));

    ragAnimTimers.push(setTimeout(() => {
      s2.classList.remove("is-hot");
      s3.classList.add("is-hot");
    }, 680));
  }

  /* ──────────────────────────────────────────────────────────
     LIVE CUSTOMIZATION ENGINE (PROMPT BOX + SETTINGS)
     ────────────────────────────────────────────────────────── */
  function applyCustomCommand(rawText) {
    const text = (rawText || "").trim();
    const low = text.toLowerCase();
    const changes = [];

    if (!low) return { handled: false, changes };

    if (low.includes("burn claude")) {
      const pClaude = state.providers.find((p) => p.id === "claude") || state.providers[0];
      if (pClaude) pClaude.pace = "Burn";
      changes.push("Claude pace -> Burn");
    }
    if (low.includes("hold codex")) {
      const pCodex = state.providers.find((p) => p.id === "codex") || state.providers[1];
      if (pCodex) pCodex.pace = "Hold";
      changes.push("Codex pace -> Hold");
    }
    if (low.includes("pause schedule")) {
      state.schedules.forEach((s) => { s.active = false; s.next = "paused"; });
      changes.push("All 4 schedules -> Paused");
    }
    if (low.includes("resume")) {
      state.schedules.forEach((s) => { s.active = true; s.next = "in 5m"; });
      changes.push("Schedules -> Resumed");
    }
    if (low.includes("auto pace")) {
      state.providers.forEach((p) => { p.pace = "Auto"; });
      changes.push("All providers -> Auto pace");
    }
    if (low.includes("strict safety")) {
      state.simpleTempo = "safe";
      changes.push("Tempo -> Safe. Guard preferences unchanged.");
    }
    if (low.includes("fast mode")) {
      state.simpleTempo = "fast";
      changes.push("Build tempo -> Fast");
    }
    if (low.includes("safe mode")) {
      state.simpleTempo = "safe";
      changes.push("Build tempo -> Safe");
    }
    if (low.includes("bonsai") || low.includes("local-first")) {
      setFallbackModel("bonsai-2.5-27b");
      syncComposerModelCascade("Bonsai (Local)", "Bonsai 2.5 27B (Local)");
      changes.push("Default model -> Bonsai 2.5 27B (Local)");
    }
    if (low.includes("flashy")) {
      applyFlashy(!state.flashy);
      changes.push("Visuals -> " + (state.flashy ? "Flashy Mode" : "Calm Flow"));
    }
    if (low.includes("light theme") || low.includes("swiss light")) {
      applyTheme("light");
      changes.push("Theme -> Swiss Light");
    }
    if (low.includes("dark theme") || low.includes("obsidian")) {
      applyTheme("dark");
      changes.push("Theme -> Obsidian Dark");
    }
    if (low.includes("high contrast") || low.includes("contrast theme")) {
      applyTheme("high-contrast");
      changes.push("Theme -> High Contrast");
    }
    if (low.includes("open orbis") || low.includes("open orbit") || low.includes("3d orbit")) {
      switchTab("constellation");
      changes.push("Opened 3D Orbis Visualizer");
    }
    if (low.includes("under the hood")) {
      applyUnderTheHood(true);
      changes.push("Under the Hood preset -> Active (0 optional modules)");
    }
    if (low.includes("default mode") || low.includes("guided mode") || low.includes("new to ai") || low.includes("new mode")) {
      applyMode("default");
      changes.push("Experience tier -> Default");
    }
    if (low.includes("vibe mode") || low.includes("vibe coder") || low.includes("simple mode")) {
      applyMode("vibe");
      changes.push("Experience tier -> Vibe");
    }
    if (low.includes("engineer mode") || low.includes("bright-box") || low.includes("bright box")) {
      applyMode("engineer");
      changes.push("Experience tier -> Engineer");
    }
    if (low.includes("complex mode") || low.includes("pro mode")) {
      applyMode("complex");
      changes.push("Experience tier -> Complex");
    }
    if (low.includes("ask clarifying") || low.includes("clarifying questions")) {
      const next = low.includes("off") || low.includes("disable") ? false : true;
      setAskClarify(next, true);
      changes.push("Ask clarifying questions -> " + (next ? "ON (2–3 Qs before editing)" : "OFF"));
    }
    if (low.includes("single agent") || low.includes("auto-delegate off") || low.includes("delegation off")) {
      setDelegationMode("off", true);
      changes.push("Auto-Delegate -> Off · Single agent");
    }
    if (low.includes("smart delegate") || low.includes("auto-split")) {
      setDelegationMode("smart", true);
      changes.push("Auto-Delegate -> Smart · Auto-split");
    }
    if (low.includes("full fleet")) {
      setDelegationMode("full", true);
      changes.push("Auto-Delegate -> Full Fleet · Parallel + blind review");
    }
    if (low.includes("maximize usage")) {
      const next = low.includes("off") || low.includes("disable") ? false : true;
      setMaxUsageEnabled(next, true);
      changes.push("Maximize Usage Mode -> " + (next ? "ON" : "OFF"));
    }

    if (changes.length > 0) {
      renderOverviewStatus();
      renderQuotas();
      renderSafety();
      renderFleet();
      renderUnderTheHoodCard();
      return { handled: true, changes };
    }
    return { handled: false, changes };
  }

  /* ──────────────────────────────────────────────────────────
     3D INTERACTIVE VISUALIZER ENGINE (#tab-constellation)
     Scoped cleanly; RAF runs ONLY while Orbit tab is active & visible.
     ────────────────────────────────────────────────────────── */
  let orbitEngine = null;

  /* ──────────────────────────────────────────────────────────
     FLEET INFRASTRUCTURE ON/OFF TOGGLES (Machines, Pipeline, Stores, Schedules, Services, Skills)
     Every item row gets a role="switch". OFF rows dim with an OFF pill, persist in localStorage,
     and matching Orbis node IDs join Orbis's disabled-node set so the constellation cascades.
     ────────────────────────────────────────────────────────── */
  const FLEET_INFRA_STORAGE_KEY = "fw_fleet_infra_toggles_v1";
  // Panel id -> category label. Keep in sync with the Fleet sub-tabs.
  const FLEET_INFRA_PANELS = [
    ["fleet-machines", "Machines"],
    ["fleet-pipeline", "Pipeline"],
    ["fleet-rag", "Stores"],
    ["fleet-schedules", "Schedules"],
    ["fleet-plugins", "Services"],
    ["fleet-skills", "Skills"]
  ];
  // When every item in a category is OFF, its Orbis category node goes OFF too.
  const FLEET_INFRA_CATEGORY_NODE = {
    Pipeline: "gate-queue", Stores: "rag", Schedules: "schedules", Services: "plugins", Skills: "skills"
  };
  // First match wins: item label -> Orbis node id.
  const FLEET_INFRA_ORBIS_MATCH = [
    [/bonsai/, "bonsai"], [/ledger/, "ledger"], [/claude/, "claude"], [/codex/, "codex"], [/gemini/, "gemini"],
    [/\brag\b|bm25|vector|embedding/, "rag"], [/hook/, "hooks"], [/\bpace\b|balancer/, "pace"],
    [/gate/, "gate-queue"], [/\bmcp\b/, "mcp-mesh"], [/memory/, "memory-sync"], [/tauri/, "tauri"],
    [/colab/, "colab-gpu"], [/watchdog/, "watchdog"], [/notify|telegram|discord/, "notify-bus"],
    [/verify|regress/, "verify-runner"], [/worktree/, "worktrees"], [/agent.?loop/, "agent-loops"],
    [/\bcli\b/, "cli"], [/daemon/, "fw-daemon"], [/laptop/, "laptop"],
    [/phone|mobile|android|iphone|\btab\b/, "mobile"], [/workstation|desktop|\bpc\b/, "workstation"]
  ];
  const FLEET_INFRA_LABEL_SELECTORS = [".machine-min-name", ".list-row-title > :first-child", ".list-row-title", ".list-row-main"];
  let fleetInfraState = fleetInfraLoad();
  const fleetInfraTotals = {};
  let fleetInfraFrame = 0;

  function fleetInfraLoad() {
    try {
      const parsed = JSON.parse(localStorage.getItem(FLEET_INFRA_STORAGE_KEY) || "{}");
      return parsed && typeof parsed === "object" && parsed.items && typeof parsed.items === "object"
        ? parsed : { items: {} };
    } catch (_) {
      return { items: {} };
    }
  }

  function fleetInfraSave() {
    try { localStorage.setItem(FLEET_INFRA_STORAGE_KEY, JSON.stringify(fleetInfraState)); } catch (_) {}
  }

  function fleetInfraIsOn(key) {
    const entry = fleetInfraState.items[key];
    return !entry || entry.on !== false;
  }

  function fleetInfraOrbisId(label) {
    const text = String(label || "").toLowerCase();
    for (const [pattern, id] of FLEET_INFRA_ORBIS_MATCH) if (pattern.test(text)) return id;
    return "";
  }

  function fleetInfraDisabledOrbisNodes() {
    const out = new Set();
    const offByCategory = {};
    Object.keys(fleetInfraState.items).forEach((key) => {
      const entry = fleetInfraState.items[key];
      if (!entry || entry.on !== false) return;
      const id = fleetInfraOrbisId(entry.label);
      if (id) out.add(id);
      offByCategory[entry.category] = (offByCategory[entry.category] || 0) + 1;
    });
    Object.keys(FLEET_INFRA_CATEGORY_NODE).forEach((cat) => {
      const total = fleetInfraTotals[cat] || 0;
      if (total > 0 && (offByCategory[cat] || 0) >= total) out.add(FLEET_INFRA_CATEGORY_NODE[cat]);
    });
    return out;
  }

  function fleetInfraSyncOrbis() {
    const ids = fleetInfraDisabledOrbisNodes();
    window.FW_ORBIS_DISABLED_NODES = ids;
    if (orbitEngine && typeof orbitEngine.setExternalDisabledNodes === "function") {
      try { orbitEngine.setExternalDisabledNodes(ids); } catch (_) {}
    }
  }

  function fleetInfraLabel(row) {
    // Name only (first child of the title): status/latency/HEAD text beside it would make the key unstable.
    // Selectors are tried in priority order (a selector list would match in document order instead).
    const title = FLEET_INFRA_LABEL_SELECTORS.map((sel) => row.querySelector(sel)).find(Boolean);
    return String((title || row).textContent || "").replace(/\s+/g, " ").trim().slice(0, 160);
  }

  function fleetInfraApplyRow(row, key) {
    const on = fleetInfraIsOn(key);
    row.classList.toggle("fw-infra-off", !on);
    const sw = row.querySelector(".fw-infra-switch");
    if (sw) sw.setAttribute("aria-checked", String(on));
    const pill = row.querySelector(".fw-infra-off-pill");
    if (pill) pill.hidden = on;
  }
