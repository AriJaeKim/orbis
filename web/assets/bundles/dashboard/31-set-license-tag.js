    if (btnRingMotion) {
      btnRingMotion.addEventListener("click", () => {
        applyRingMotion(!oState.ringMotion);
        try { localStorage.setItem(RING_MOTION_STORAGE_KEY, oState.ringMotion ? "1" : "0"); } catch (_) {}
        showToast(oState.ringMotion ? "Orbis ring motion ON" : "Orbis ring motion OFF");
      });
    }
    applyRingMotion(oState.ringMotion);

    dom.btnPause.addEventListener("click", () => {
      if (oState.reducedMotion && !oState.manualPaused) {
        oState.reducedMotion = false;
        oState.manualPaused = false;
      } else {
        oState.manualPaused = !oState.manualPaused;
      }
      updateMotionUi();
      if (isAnimationPaused()) {
        stopLoop();
        if (oState.isActive && oState.webglActive) renderWebGLFrame(0);
      } else {
        startLoop();
      }
    });

    dom.btnRetryWebgl.addEventListener("click", () => {
      initPromise = null;
      ensureThreeInitialized();
    });

    document.addEventListener("visibilitychange", () => {
      oState.docHidden = document.hidden === true;
      updateMotionUi();
      if (isAnimationPaused()) {
        stopLoop();
      } else if (oState.webglActive && isOrbisTabActive()) {
        startLoop();
      }
    });

    if (reducedMotionMQ && reducedMotionMQ.addEventListener) {
      reducedMotionMQ.addEventListener("change", (ev) => {
        oState.reducedMotion = ev.matches;
        updateMotionUi();
        if (isAnimationPaused()) {
          stopLoop();
          if (oState.isActive && oState.webglActive) renderWebGLFrame(0);
        } else if (oState.webglActive) {
          startLoop();
        }
      });
    }

    window.addEventListener("resize", scheduleResizeStage, { passive: true });

    dom.engineSubtitle.textContent = nodes.length + "-Node Three.js WebGL Instrument";
    updateAllUI();

    return {
      setActive(active) {
        oState.isActive = !!active;
        updateMotionUi();
        if (oState.isActive) {
          if (sceneBuilt && oState.webglActive) {
            resizeStage();
            applyThemeToScene();
            syncSceneStyles();
            if (!isAnimationPaused()) {
              startLoop();
            } else {
              renderWebGLFrame(0);
            }
          } else {
            ensureThreeInitialized();
          }
        } else {
          stopLoop();
        }
      },
      setTheme(themeName, customPal) {
        oState.theme = THEME_PALETTES[themeName] ? themeName : "dark";
        if (customPal !== undefined) {
          oState.customPalette = (customPal && typeof customPal === "object") ? customPal : null;
        }
        applyThemeToScene();
        syncSceneStyles();
        if (oState.isActive) requestRenderOnce();
      },
      setCustomPalette(customPal) {
        oState.customPalette = (customPal && typeof customPal === "object") ? customPal : null;
        applyThemeToScene();
        syncSceneStyles();
        if (oState.isActive) requestRenderOnce();
      },
      setMode,
      getMode() { return oState.mode; },
      setDensity(nextDensity) {
        oState.density = nextDensity === "detailed" ? "detailed" : "calm";
        syncSceneStyles();
        if (oState.webglActive) {
          updateHtmlLabels();
        } else if (dom.svgFallback && dom.svgFallback.classList.contains("is-visible")) {
          renderSvgFallback();
        }
        requestRenderOnce();
      },
      getDensity() { return oState.density; },
      setShowThreads,
      getShowThreads() { return !!oState.showThreads; },
      setMuteOffline,
      getMuteOffline() { return !!oState.muteOffline; },
      // Fleet Infrastructure toggles: nodes in this set are disabled; nodes it disabled earlier come back.
      setExternalDisabledNodes(ids) {
        const next = new Set(Array.from(ids || []));
        let changed = false;
        nodes.forEach((n) => {
          if (n.isThread) return;
          if (next.has(n.id) && n.enabled) { n.enabled = false; n.fwExternalOff = true; changed = true; }
          else if (!next.has(n.id) && n.fwExternalOff) { n.enabled = true; n.fwExternalOff = false; changed = true; }
        });
        if (changed) { updateAllUI(); syncSceneStyles(); updateOrbitLauncherSummary(); requestRenderOnce(); }
        return changed;
      },
      getExternalDisabledNodes() { return nodes.filter((n) => n.fwExternalOff).map((n) => n.id); },
      setRingOrder,
      getRingOrder() { return oState.ringOrder.slice(); },
      get2DView() { return { panX: view2d.panX, panY: view2d.panY, zoom: view2d.zoom }; },
      reset2DView() { resetCamera(); },
      getNodeRingPositions() {
        const out = {};
        nodes.forEach((n) => {
          if (n.isThread) return;
          const tilt = RING_TILTS[n.shell] || null;
          out[n.id] = {
            shell: n.shell,
            ringGroup: n.ringGroup,
            r2: Math.hypot(n.p2.x, n.p2.z),
            r3: Math.hypot(n.p3.x, n.p3.y, n.p3.z),
            expectedR3: SHELL_META[n.shell] ? SHELL_META[n.shell].r3 : 0,
            p3: { x: n.p3.x, y: n.p3.y, z: n.p3.z },
            cur: { x: n.cur.x, y: n.cur.y, z: n.cur.z },
            tilt: tilt ? { rx: tilt.rx, rz: tilt.rz } : null
          };
        });
        return out;
      },
      getThreadNodeCount() { return nodes.filter((n) => !!n.isThread).length; },
      setScenario,
      emitRealTrace,
      getTelemetryFeed() { return liveTelemetryFeed.slice(); },
      getFiringIds() { return nodes.filter((n) => isNodeFiring(n)).map((n) => n.id); },
      getActivePacketCount() { return lastActivePacketCount; },
      getActivePulseCount() { return lastActivePulseCount; },
      updateLive: applyLiveToOrbit,
      setT3Agents,
      resize: resizeStage,
      isRunning() { return oState.rafId !== 0; },
      isWebglActive() { return oState.webglActive; },
      isFallbackVisible() { return dom.svgFallback.classList.contains("is-visible"); },
      getTheme() { return oState.theme; },
      whenReady() { return initPromise || Promise.resolve(oState.webglActive); },
      getSummary() {
        const stats = computeOnlineAndFlow();
        return {
          hasLiveData: !!liveOrbitKpis.hasLiveData,
          online: stats.onlineCount,
          total: nodes.length,
          mode: oState.mode,
          scenario: oState.scenario,
          flowText: stats.flowText,
          activeStreams: liveOrbitKpis.activeStreams,
          hooksSummary: liveOrbitKpis.hooksSummary,
          firingCount: nodes.filter((n) => isNodeFiring(n)).length,
          activePackets: lastActivePacketCount,
          activePulses: lastActivePulseCount,
          autoOrbit: oState.autoOrbit
        };
      }
    };
  }
  /* ──────────────────────────────────────────────────────────
     HONOR RIBBON & LICENSE UNLOCK
     ────────────────────────────────────────────────────────── */
  function setLicenseTag(text, ok) {
    const tag = $("settingsLicenseTag");
    if (tag) { tag.textContent = text; tag.className = "tag " + (ok ? "ok" : "amber"); }
  }
  async function refreshLicenseTag() {
    try {
      const res = await fetch("/v1/license", { cache: "no-store", credentials: "same-origin" });
      const d = res.ok ? await res.json().catch(() => null) : null;
      if (d?.status === "missing" && d.perpetual_fallback === true) setLicenseTag("Local · Unlocked", true);
      else if (d && typeof d.status === "string") setLicenseTag(d.valid === true ? "Licensed" : "License " + d.status, d.valid === true);
      else setLicenseTag("License status unknown", false);
    } catch (_) { setLicenseTag("License status unknown", false); }
  }
  async function unlockLicense(keyVal) {
    const clean = (keyVal || "").trim();
    if (!clean) { showToast("Paste the signed license to verify it"); return; }
    let d = null, why = "";
    try {
      const res = await fetch("/v1/license/import", { method: "POST", cache: "no-store", credentials: "same-origin", headers: { "Content-Type": "application/json" }, body: clean });
      const body = await res.json().catch(() => null);
      if (res.ok && body && body.valid === true && body.status === "valid") d = body;
      else why = res.ok && body ? "license " + body.status : (body && body.error && (body.error.code || body.error)) || "HTTP " + res.status;
    } catch (_) { why = "daemon unreachable"; }
    if (!d) { showToast("License not verified: " + why + " — ribbon kept"); return; }
    state.licensed = true;
    $("honorRibbon").classList.add("is-hidden");
    setLicenseTag("Licensed", true);
    if ($("settingsLicenseBtn")) $("settingsLicenseBtn").textContent = "Verified";
    showToast("License verified by the daemon" + (d.edition ? " (" + d.edition + ")" : "") + " — evaluation ribbon removed");
  }

  /* ──────────────────────────────────────────────────────────
     COMPOSER INTERACTIONS + GOAL-FIRST CLARITY ENGINE
     ────────────────────────────────────────────────────────── */
  const SAMPLE_ATTACHMENTS = ["schema.sql", "layout-390.png", "auth-trace.log"];

  const GOAL_IDEAS = [
    "Review my open pull requests, flag anything risky, and suggest what to merge first",
    "Check provider pacing and active machines, then recommend how to split today's work",
    "Suggest 3 quick UX wins for [screen or flow] that improve clarity on mobile",
    "Audit [area] for edge cases and regressions, summarize findings, and confirm checks pass",
    "Draft a concise overnight run plan with clear stopping conditions and verification checks",
    "Summarize what shipped recently, what's blocked, and the top 3 next moves"
  ];
  let goalIdeaIdx = 0;

  const GOAL_STARTERS = {
    brainstorm: "Suggest 3 high-impact ideas for [project or page], ranked by user value and effort",
    status: "Summarize what shipped recently, what's blocked, and the top 3 next moves"
  };

  const FW_CMD_PATTERNS = [
    "burn claude", "hold codex", "pause schedule", "resume", "auto pace",
    "strict safety", "fast mode", "safe mode", "bonsai", "local-first",
    "flashy", "light theme", "dark theme", "high contrast", "contrast theme",
    "open orbis", "open orbit", "3d orbit", "under the hood", "new to ai", "simple mode", "pro mode",
    "ask clarifying", "clarifying questions", "single agent", "auto-delegate", "auto-split",
    "full fleet", "maximize usage"
  ];

  function evaluateGoalClarity(rawText) {
    const text = (rawText || "").trim();
    if (!text) return { state: "idle", text: "" };

    const low = text.toLowerCase();
    const words = text.split(/\s+/).filter(Boolean);
    if (words.length <= 6 && FW_CMD_PATTERNS.some((p) => low.includes(p))) {
      return {
        state: "command",
        text: "Fleet Watch command — applies live on send"
      };
    }

    const hasQuestionMark = /\?\s*$/.test(text);
    const startsLikeQuestion = /^(why|how|what|where|when|who|is|are|can|could|would|does|do|did|help)\b/i.test(text);
    const hasActionVerb = new RegExp(
      "\\b(fix|add|build|ship|create|update|refactor|polish|refine|audit|verify|test|check|remove|replace|implement|resolve|" +
      "migrate|optimize|harden|clean|wire|make|ensure|prevent|stop|move|rename|split|merge|upgrade|convert|support|enable|" +
      "disable|write|run|debug|patch|repair|improve|redesign|simplify)\\b",
      "i").test(text);
    const hasDoneCondition =
      new RegExp(
        "\\b(verify|verified|pass|passes|passing|test|tests|spec|specs|build|builds|clean|cleanly|zero|0\\s|without|confirm|" +
        "confirmed|ready|so\\s+(that|users|it)|until|returns?|works?|working|renders?|overflow|done|complete|match|matches|report|" +
        "summarize|green|error|errors|regression|regressions|worktree|screenshots?|mobile|desktop|behavior)\\b",
        "i").test(text);

    const isShort = words.length < 7;
    const isQuestionOnly = (hasQuestionMark || startsLikeQuestion) && !(hasActionVerb && hasDoneCondition);

    if (isShort || isQuestionOnly || !hasActionVerb || !hasDoneCondition) {
      return {
        state: "nudge",
        text: "Tip: add what 'done' looks like so your AI finishes in one pass"
      };
    }

    return {
      state: "clear",
      text: "Clear goal — ready for one-pass execution"
    };
  }


  const RAG_TRACE_UI = {
    copyFeedbackMs: 1500,
    maxItems: 8,
    maxSnippetChars: 512,
    maxContextChars: 4096,
    scoreDecimals: 2,
    unknownLabel: "n/a"
  };

  function fwNormalizeRagTrace(raw, fallbackContextPreview) {
    if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
    const engine = typeof (raw.engine ?? raw.rag_engine) === "string"
      ? String(raw.engine ?? raw.rag_engine).trim()
      : "";
    const status = typeof (raw.status ?? raw.rag_status) === "string"
      ? String(raw.status ?? raw.rag_status).trim()
      : "";
    if (!engine && !status) return null;
    const finiteNonNeg = (v) => (typeof v === "number" && Number.isFinite(v) && v >= 0 ? v : null);
    const hits = finiteNonNeg(raw.hits ?? raw.rag_hits);
    const latencyMs = finiteNonNeg(raw.latency_ms ?? raw.latencyMs ?? raw.rag_latency_ms);
    const injectedBytes = finiteNonNeg(raw.injected_bytes ?? raw.injectedBytes);
    const timings = raw.stage_timings;
    let modeLabel = "";
    const stages = [];
    if (timings && typeof timings === "object" && !Array.isArray(timings)) {
      if (timings.vector_mode === "hybrid_rrf") {
        modeLabel = "Hybrid RRF";
      } else if (timings.vector_mode === "lexical_fallback") {
        const reasons = {
          no_query_embedding: "no query embedding",
          embedder_unavailable: "embedder offline",
          no_collection: "no vector index",
          search_failed: "vector search failed",
          stage_timeout: "stage timeout",
          worker_saturated: "workers saturated",
          provider_failed: "provider failed"
        };
        const code = timings.vector_fallback_reason;
        modeLabel = "Lexical fallback";
        if (typeof code === "string" && Object.hasOwn(reasons, code)) modeLabel += " (" + reasons[code] + ")";
      }
      for (const stage of ["lexical", "vector", "fusion", "total"]) {
        const ms = finiteNonNeg(timings[stage + "_ms"]);
        if (ms !== null) stages.push(stage + " " + ms + "ms");
      }
    }
    const rawSources = Array.isArray(raw.sources)
      ? raw.sources
      : (Array.isArray(raw.rag_sources) ? raw.rag_sources : []);
    const sources = rawSources
      .map((s) => (typeof s === "string" ? s.trim() : ""))
      .filter(Boolean)
      .slice(0, RAG_TRACE_UI.maxItems);
    const rawItems = Array.isArray(raw.items) ? raw.items : [];
    const items = [];
    for (let i = 0; i < rawItems.length && items.length < RAG_TRACE_UI.maxItems; i++) {
      const it = rawItems[i];
      if (!it || typeof it !== "object" || Array.isArray(it)) continue;
      const source = typeof it.source === "string" ? it.source.trim() : "";
      const kind = typeof it.kind === "string" && it.kind.trim() ? it.kind.trim() : "item";
      const pathOrId = typeof (it.path_or_id ?? it.pathOrId ?? it.path ?? it.id) === "string"
        ? String(it.path_or_id ?? it.pathOrId ?? it.path ?? it.id).trim()
        : "";
      if (!source && !pathOrId) continue;
      const score = (typeof it.score === "number" && Number.isFinite(it.score)) ? it.score : null;
      const rawSnippet = typeof it.snippet === "string" ? it.snippet.trim() : "";
      const snippet = rawSnippet.length > RAG_TRACE_UI.maxSnippetChars
        ? rawSnippet.slice(0, RAG_TRACE_UI.maxSnippetChars)
        : rawSnippet;
      items.push({ source, kind, pathOrId, score, snippet });
    }
    const rawCtx = raw.retrieved_context ?? raw.retrievedContext ?? fallbackContextPreview;
    const trimmedCtx = typeof rawCtx === "string" ? rawCtx.trim() : "";
    const retrievedContext = trimmedCtx
      ? (trimmedCtx.length > RAG_TRACE_UI.maxContextChars
          ? trimmedCtx.slice(0, RAG_TRACE_UI.maxContextChars)
          : trimmedCtx)
      : null;
    return {
      engine: engine || RAG_TRACE_UI.unknownLabel,
      status: status || RAG_TRACE_UI.unknownLabel,
      reason: String(raw.reason || raw.rag_reason || "").trim().slice(0, 160),
      hits,
      latencyMs,
      injectedBytes,
      modeLabel,
      stages,
      sources,
      items,
      retrievedContext
    };
  }

  function fwFormatRagTraceSummary(trace) {
    const hitsTxt = trace.hits === null
      ? (RAG_TRACE_UI.unknownLabel + " hits")
      : (Math.trunc(trace.hits) + " " + (Math.trunc(trace.hits) === 1 ? "hit" : "hits"));
    const latTxt = trace.latencyMs === null
      ? RAG_TRACE_UI.unknownLabel
      : (Math.round(trace.latencyMs) + "ms");
    return ["RAG Trace", trace.engine, hitsTxt, latTxt, trace.status, trace.reason].filter(Boolean).join(" · ");
  }

  function fwFormatRagTraceItemLine(item) {
    const tag = "[" + (item.source || "rag") + "/" + (item.kind || "item") + "]";
    const loc = item.pathOrId || RAG_TRACE_UI.unknownLabel;
    const scorePart = item.score !== null ? (" (score=" + item.score.toFixed(RAG_TRACE_UI.scoreDecimals) + ")") : "";
    const snippetPart = item.snippet ? (" : " + item.snippet) : "";
    return tag + " " + loc + scorePart + snippetPart;
  }

  function fwFormatRagTraceClipboard(trace) {
    const lines = [
      fwFormatRagTraceSummary(trace),
      "injected_bytes=" + (trace.injectedBytes !== null ? Math.trunc(trace.injectedBytes) : RAG_TRACE_UI.unknownLabel)
    ];
    if (trace.modeLabel) lines.push("retrieval_mode=" + trace.modeLabel);
    if (trace.stages.length) lines.push("stages: " + trace.stages.join(" · "));
    if (trace.sources.length) lines.push("sources=" + trace.sources.join(", "));
    if (trace.items.length) {
      lines.push("items:");
      trace.items.forEach((item) => lines.push("- " + fwFormatRagTraceItemLine(item)));
    } else if (trace.retrievedContext) {
      lines.push("retrieved_context:");
      lines.push(trace.retrievedContext);
    }
    return lines.join("\n");
  }

