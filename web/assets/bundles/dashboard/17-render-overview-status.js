  /* ──────────────────────────────────────────────────────────
     RENDERERS: OVERVIEW, QUOTAS, PIPELINE, SAFETY, FLEET, RAG
     ────────────────────────────────────────────────────────── */
  function renderOverviewStatus(force) {
    if (!liveData) {
      liveRenderFp.overview = "";
      renderOverviewProviders();
      applyOverviewBlockVisibility();
      return;
    }
    const prView = openPrView(liveData.open_prs);
    const overviewFp = state.mode + "|" + state.simpleTempo + "|" + fwSliceFingerprint({
      overviewBlocks: state.overviewBlocks,
      providers: liveData.providers,
      hardware: liveData.hardware,
      gate_queue: liveData.gate_queue,
      services: liveData.services,
      open_prs: [liveData.open_prs?.ok, prView.visible, prView.label],
      timeline_estimates: liveData.timeline_estimates,
      stateProviders: state.providers
    });
    if (!force && liveRenderFp.overview === overviewFp) {
      return;
    }
    liveRenderFp.overview = overviewFp;
    const provs = liveData.providers || {};
    const claude = provs.claude || {};
    const codex = provs.codex || {};
    const gemini = provs.gemini || {};
    const hw = liveData.hardware || {};
    const gq = liveData.gate_queue || {};
    const gqAvailable = Boolean(liveData.gate_queue) && gq.available !== false;
    const svcs = liveData.services || {};
    const conflicts = prView.conflicts.length;
    const drafts = prView.recent.filter((p) => !!p.isDraft).length;
    const level = String(provs.level || "unknown").toUpperCase();
    const gqText = gqAvailable
      ? ((gq.running || []).length + " running / " + (gq.queued || []).length + " queued")
      : "unavailable";

    let sentence = "";
    let badge = "Live";
    let ledClass = "led ok";
    if (level === "STOP" || (claude.ok && claude.session_pct >= 95)) {
      badge = "Quota STOP";
      ledClass = "led danger";
      sentence = "Claude 5h window is at " + fmtPctOrUnknown(claude.session_pct) + " (resets " + fmtClockShort(claude.session_resets_at) + "). Codex 7d is " + fmtPctOrUnknown(
        codex.weekly_pct) + "; Gemini is " + (gemini.ok ? fmtPctOrUnknown(gemini.weekly_pct) : "Unknown") + ".";
    } else if (!claude.ok) {
      badge = "Check Meter";
      ledClass = "led amber";
      sentence = "Claude meter unavailable (Unknown ≠ 0%). Codex 7d: " + fmtPctOrUnknown(codex.weekly_pct) + " · CORE gate: " + gqText + ".";
    } else if (state.mode === "default") {
      badge = "Live & Ready";
      ledClass = "led ok";
      const gatePart = gqAvailable
        ? ((gq.running || []).length + " gate running")
        : "CORE gate unavailable";
      sentence = "Claude is at " + fmtPctOrUnknown(claude.session_pct)
        + " (5h) and Codex at " + fmtPctOrUnknown(codex.weekly_pct)
        + " (7d). " + gatePart + ", " + prView.label + " PRs.";
    } else {
      badge = level === "OK" ? "Live · Healthy" : ("Live · " + level);
      ledClass = level === "WARN" ? "led amber" : "led ok";
      sentence = "Claude 5h " + fmtPctOrUnknown(claude.session_pct)
        + " (resets " + fmtClockShort(claude.session_resets_at)
        + ") · Codex 7d " + fmtPctOrUnknown(codex.weekly_pct)
        + " · CORE " + gqText + ".";
    }

    if ($("simpleStatusSentence")) $("simpleStatusSentence").textContent = sentence;
    if ($("simpleStatusBadge")) $("simpleStatusBadge").textContent = badge;
    if ($("simpleStatusLed")) $("simpleStatusLed").className = ledClass;
    if ($("simpleStatusMinSummary")) $("simpleStatusMinSummary").textContent = sentence;

    if ($("paceSafeBtn")) {
      $("paceSafeBtn").classList.toggle("is-active", state.simpleTempo === "safe");
      $("paceSafeBtn").setAttribute("aria-pressed", String(state.simpleTempo === "safe"));
    }
    if ($("paceFastBtn")) {
      $("paceFastBtn").classList.toggle("is-active", state.simpleTempo === "fast");
      $("paceFastBtn").setAttribute("aria-pressed", String(state.simpleTempo === "fast"));
    }
    if ($("simplePaceDesc")) {
      $("simplePaceDesc").textContent = state.simpleTempo === "safe"
        ? "Preview toggle · Live pacing governed by usage-ledger daemon"
        : "Preview toggle · Live pacing governed by usage-ledger daemon";
    }

    // Pro KPI Strip (100% real /v1/live)
    if ($("kpiClaudeLabel")) $("kpiClaudeLabel").textContent = "Claude 5h / 7d";
    if ($("kpiClaudeVal")) {
      $("kpiClaudeVal").textContent = claude.ok
        ? (fmtPctOrUnknown(claude.session_pct) + " · " + fmtPctOrUnknown(claude.weekly_pct))
        : "Unknown";
    }
    if ($("kpiClaudeSub")) {
      $("kpiClaudeSub").textContent = claude.ok
        ? ("Reset " + fmtClockShort(claude.session_resets_at) + " · " + level)
        : (claude.error || "No reading");
    }
    if ($("kpiClaudeLed")) {
      $("kpiClaudeLed").className = "led " + (!claude.ok ? "" : (level === "STOP" ? "danger" : (claude.session_pct >= 80 ? "amber" : "ok")));
    }

    if ($("kpiCodexLabel")) $("kpiCodexLabel").textContent = "Codex 7d";
    if ($("kpiCodexVal")) $("kpiCodexVal").textContent = codex.ok ? fmtPctOrUnknown(codex.weekly_pct) : "Unknown";
    if ($("kpiCodexSub")) {
      $("kpiCodexSub").textContent = codex.ok
        ? ("Reset " + fmtDateTimeShort(codex.weekly_resets_at) + (codex.plan_type ? " · " + codex.plan_type : ""))
        : (codex.error || "No reading");
    }
    if ($("kpiCodexLed")) $("kpiCodexLed").className = "led " + (!codex.ok ? "" : (codex.weekly_pct >= 85 ? "amber" : "accent"));

    if ($("kpiRamVal")) {
      $("kpiRamVal").textContent = hw.ram && hw.ram.total_gb != null
        ? (hw.ram.used_gb + " / " + hw.ram.total_gb + "G")
        : "Unknown";
    }
    if ($("kpiRamSub")) {
      $("kpiRamSub").textContent = (hw.ram && hw.ram.used_pct != null ? (hw.ram.used_pct + "% · Commit " + hw.ram.commit_pct + "%") : "—") +
        (hw.cpu_pct != null ? (" · CPU " + hw.cpu_pct + "%") : "");
    }
    if ($("kpiRamLed")) {
      const rp = hw.ram && hw.ram.used_pct != null ? hw.ram.used_pct : 0;
      $("kpiRamLed").className = "led " + (rp >= 90 ? "danger" : (rp >= 78 ? "amber" : "ok"));
    }

    const runArr = gqAvailable && Array.isArray(gq.running) ? gq.running : [];
    const qArr = gqAvailable && Array.isArray(gq.queued) ? gq.queued : [];
    if ($("kpiStreamsVal")) {
      $("kpiStreamsVal").textContent = gqAvailable ? (runArr.length + " run · " + qArr.length + " q") : "Unknown";
    }
    if ($("kpiStreamsSub")) {
      const teRun = (liveData && liveData.timeline_estimates && Array.isArray(liveData.timeline_estimates.running))
        ? liveData.timeline_estimates.running[0]
        : null;
      if (!gqAvailable) {
        $("kpiStreamsSub").textContent = "CORE gate queue unavailable";
      } else {
        $("kpiStreamsSub").textContent = runArr.length > 0
          ? ("PR #" + runArr[0].pr + " · " + fmtEtaMins(runArr[0].elapsed_s) + (teRun ? (" · " + fmtEtaRange(teRun.rem_p50_s, teRun.rem_p80_s) + " left") : ""))
          : ("Idle · " + (gq.counts ? (gq.counts.passed + " passed") : "ready"));
      }
    }
    if ($("kpiStreamsLed")) {
      $("kpiStreamsLed").className = "led " + (!gqAvailable ? "amber" : (runArr.length > 0 ? "accent" : "ok"));
    }

    const prOk = !!(liveData.open_prs && liveData.open_prs.ok);
    if ($("kpiPrsVal")) $("kpiPrsVal").textContent = prOk ? prView.label : "Unknown";
    if ($("kpiPrsSub")) $("kpiPrsSub").textContent = prOk ? (conflicts + " conflicts · " + drafts + " recent drafts") : "gh unavailable";
    if ($("kpiPrsLed")) $("kpiPrsLed").className = "led " + (!prOk ? "" : (conflicts > 0 ? "danger" : "ok"));

    const bUp = !!(svcs.bonsai && svcs.bonsai.up);
    const tUp = !!(svcs.t3_code && svcs.t3_code.up);
    const dUp = !!(svcs.usage_daemon && svcs.usage_daemon.up);
    if ($("kpiRagVal")) $("kpiRagVal").textContent = "T3 " + (tUp ? "UP" : "OFF") + " · DMN " + (dUp ? "UP" : "STALE");
    if ($("kpiRagSub")) {
      $("kpiRagSub").textContent = "Daemon " + (dUp ? ("age " + svcs.usage_daemon.age_s + "s") : "stale") + " · Bonsai " + (bUp ? (svcs.bonsai.latency_ms + "ms") : "standby");
    }
    if ($("kpiRagLed")) $("kpiRagLed").className = "led " + (tUp && dUp ? "ok" : "amber");

    renderProGuidance(liveData);

    if ($("kpiMinSummary")) {
      $("kpiMinSummary").textContent =
        "Claude " + (claude.ok ? fmtPctOrUnknown(claude.session_pct) : "Unknown") +
        " · Codex " + (codex.ok ? fmtPctOrUnknown(codex.weekly_pct) : "Unknown") +
        " · RAM " + fmtPctOrUnknown(hw.ram && hw.ram.used_pct) +
        " · CORE " + (gqAvailable ? (runArr.length + "r/" + qArr.length + "q") : "Unknown");
    }

    renderOverviewProviders();
    applyOverviewBlockVisibility();
  }

  function renderQuotas(force) {
    const simpleMount = $("simpleQuotasMount");
    if (!simpleMount) return window.refreshPaceGoal?.(state.providers);
    const quotasFp = state.mode + "|" + fwSliceFingerprint({
      providers: state.providers,
      colab: window.__fwColabPacingCache || null
    });
    if (!force && liveRenderFp.quotas === quotasFp && simpleMount.childElementCount > 0) {
      return;
    }
    window.refreshPaceGoal?.(state.providers);
    liveRenderFp.quotas = quotasFp;
    simpleMount.innerHTML = "";

    const simpleList = state.providers.filter((p) => p.enabledOnOverview !== false && (!p.proOnly || p.custom));
    (simpleList.length > 0 ? simpleList : state.providers.filter((p) => !p.proOnly)).forEach((p) => {
      const card = document.createElement("div");
      card.setAttribute("data-provider-card", p.id);
      const has5 = p.win5h != null && isFinite(Number(p.win5h));
      const has7 = p.win7d != null && isFinite(Number(p.win7d));
      const isDrain = String(p.category || "").toLowerCase() === "cloud";
      const disp5 = has5 ? (isDrain ? Math.round(Math.max(0, Math.min(100, 100 - Number(p.win5h))) * 10) / 10 : Number(p.win5h)) : null;
      const disp7 = has7 ? (isDrain ? Math.round(Math.max(0, Math.min(100, 100 - Number(p.win7d))) * 10) / 10 : Number(p.win7d)) : null;
      const suffix = isDrain ? " left" : "";
      const fill5 = !has5 ? "is-unknown" : (p.win5h >= 95 ? "danger" : (p.win5h > 80 ? "amber" : (p.color || "ok")));
      const fill7 = !has7 ? "is-unknown" : (p.win7d >= 95 ? "danger" : (p.win7d > 75 ? "amber" : (p.color || "ok")));
      const w5 = has5 ? Math.max(3, Math.min(100, disp5)) : 100;
      const w7 = has7 ? Math.max(3, Math.min(100, disp7)) : 100;

      if (state.mode === "default" || state.mode === "vibe") {
        card.className = "quota-card";
        card.innerHTML =
          '<div class="quota-header-row">' +
            '<div class="quota-provider-id">' +
              '<span class="led ' + escapeHtml(p.color || "ok") + '"></span>' +
              '<span class="quota-provider-name">' + escapeHtml(p.name) + '</span>' +
            '</div>' +
            '<span class="simple-quota-time">' + escapeHtml(p.remainingText) + '</span>' +
          '</div>' +
          '<div class="meter-block">' +
            '<div class="meter-meta"><span class="meter-label">' + escapeHtml(p.short || "5h / Rolling") + '</span><span class="meter-nums">' + escapeHtml(has5 ? (fmtPctOrUnknown(
              disp5) + suffix) : (p.bar1NaText || "Unknown")) + '</span></div>' +
            '<div class="meter-track"><div class="meter-fill ' + escapeHtml(fill5) + '" style="width:' + w5 + '%"></div></div>' +
          '</div>' +
          '<div class="meter-block">' +
            '<div class="meter-meta"><span class="meter-label">' + escapeHtml(p.bar2Label || "7d Weekly") + '</span><span class="meter-nums">' + escapeHtml(has7 ? (fmtPctOrUnknown(
              disp7) + suffix) : "Unknown") + '</span></div>' +
            '<div class="meter-track"><div class="meter-fill ' + escapeHtml(fill7) + '" style="width:' + w7 + '%"></div></div>' +
          '</div>' +
          '<div class="quota-foot">' +
            '<span>' + escapeHtml(p.resetText) + '</span>' +
            '<span>' + escapeHtml(p.simpleNote) + '</span>' +
          '</div>' +
          (p.id === "colab" && typeof window.__fwRenderColabControlsHtml === "function" ? window.__fwRenderColabControlsHtml() : '');
      } else {
        const primaryPct = has7 ? disp7 : (has5 ? disp5 : null);
        const barPct = primaryPct != null ? Math.max(3, Math.min(100, primaryPct)) : 100;
        card.className = "simple-quota-row";
        card.innerHTML =
          '<div class="simple-quota-top">' +
            '<span class="simple-quota-name">' + escapeHtml(p.name) + '</span>' +
            '<span class="simple-quota-time">' + escapeHtml(p.remainingText) + '</span>' +
          '</div>' +
          '<div class="meter-track"><div class="meter-fill ' + escapeHtml(primaryPct == null ? "is-unknown" : (p.color || "ok")) + '" style="width:' + barPct + '%"></div></div>' +
          '<div class="switch-sub" style="margin-top:8px;">' + escapeHtml(p.simpleNote) + '</div>' +
          (p.id === "colab" && typeof window.__fwRenderColabControlsHtml === "function" ? window.__fwRenderColabControlsHtml() : '');
      }
      simpleMount.appendChild(card);
    });
    if (typeof window.__fwBindColabControls === "function") {
      window.__fwBindColabControls(simpleMount);
    }

    syncTimelineQuotaSummary();
  }

  /* ── High-Signal Home Operational Cockpit (fail-closed, XSS-safe DOM) ── */
  const HOME_COCKPIT_AUX_TTL_MS = 15000, HOME_COCKPIT_POLL_MS = 30000;
  const HOME_COCKPIT_HIDDEN_POLL_MS = 120000, HOME_COCKPIT_TIMEOUT_MS = 8000;
  const homeAuxState = (window.__fwHomeCockpitAux = window.__fwHomeCockpitAux || {
    peers: null, approvals: null, delegates: null, colab: null, localLlm: null, doctor: null, fetchedAtMs: 0,
  });
  let homeAuxInFlight = null;
  const HOME_ACTIVE_DELEGATE_STATES = new Set(["starting", "queued", "running", "working", "pending", "in_progress"]);
  const HOME_TERMINAL_DELEGATE_STATES = new Set(["completed", "blocked", "no_change", "failed", "cancelled", "continued"]);
  function fwHomeCount(v) { return Array.isArray(v) ? v.length : (typeof v === "number" && Number.isFinite(v) ? v : null); }
  function fwHomeActiveDelegates(value) {
    if (!Array.isArray(value)) return typeof value === "number" && Number.isFinite(value) ? value : null;
    let count = 0;
    for (const entry of value) {
      const raw = entry && typeof entry === "object" ? (entry.state ?? entry.status) : null;
      const st = typeof raw === "string" ? raw.trim().toLowerCase() : "";
      if (HOME_ACTIVE_DELEGATE_STATES.has(st)) count += 1;
      else if (!HOME_TERMINAL_DELEGATE_STATES.has(st)) return null;
    }
    return count;
  }
  function fwHomePct(v) { return typeof v === "number" && Number.isFinite(v) ? Math.round(v * 10) / 10 : null; }
  function fwHomeReset(iso, leftS) {
    if (leftS != null && Number.isFinite(Number(leftS))) return "Resets in " + fmtDurShort(Math.max(0, Math.round(Number(leftS))));
    const ms = iso ? Date.parse(iso) : NaN;
    if (!Number.isFinite(ms)) return "Reset unknown";
    const diff = Math.max(0, Math.round((ms - Date.now()) / 1000));
    return diff > 0 ? "Resets in " + fmtDurShort(diff) : "Resetting now";
  }
  function fwHomePace(row, globalLevel) {
    if (!row || !row.ok) return { label: "Unknown", tone: "unknown" };
    const lv = String(row.level || globalLevel || "").toUpperCase();
    const s = fwHomePct(row.session_pct), w = fwHomePct(row.weekly_pct), exp = fwHomePct(row.weekly_elapsed_pct);
    if (lv === "STOP" || (s != null && s >= 95)) return { label: "STOP", tone: "danger" };
    if (lv === "WARN" || lv === "SLOW" || (s != null && s >= 80) || (w != null && exp != null && w - exp >= 5)) return { label: "SLOW", tone: "warn" };
    return s != null || w != null ? { label: "ON PACE", tone: "ok" } : { label: "Unknown", tone: "unknown" };
  }
  function fwHomeCockpitModel(live, aux, connected) {
    const liveAux = connected && aux && typeof aux === "object" ? aux : null;
    const liveColabRt = connected ? window.__fwColabRuntime || null : null;
    const provs = connected && live && live.providers ? live.providers : {};
    const providers = [["claude", "Claude"], ["codex", "Codex"], ["gemini", "Gemini"]].map(([id, label]) => {
      const row = provs[id] && typeof provs[id] === "object" ? provs[id] : null, ok = Boolean(connected && row && row.ok);
      const sPct = ok ? fwHomePct(row.session_pct) : null, wPct = ok ? fwHomePct(row.weekly_pct) : null;
      const hasAny = sPct != null || wPct != null, pace = fwHomePace(row, id === "claude" ? provs.level : null);
      const valText = !ok || !hasAny ? "Unknown" : [sPct != null ? "5h " + sPct + "%" : null, wPct != null ? "7d " + wPct + "%" : null].filter(Boolean).join(" · ");
      const resetText = ok ? fwHomeReset(row.session_resets_at || row.weekly_resets_at, row.session_left_s ?? row.weekly_left_s) : "Unavailable";
      return { id, label, ok: ok && hasAny, primaryPct: sPct ?? wPct, valText, pace: pace.label, tone: pace.tone, resetText };
    });
    const hw = connected && live && live.hardware ? live.hardware : {};
    const ramPct = hw.ram && Number.isFinite(Number(hw.ram.used_pct)) ? fwHomePct(Number(hw.ram.used_pct)) : null;
    const cpuPct = hw.cpu_pct != null && Number.isFinite(Number(hw.cpu_pct)) ? fwHomePct(Number(hw.cpu_pct)) : null;
    const pData = liveAux && liveAux.peers, peerList = pData && Array.isArray(pData.peers) ? pData.peers : null;
    const peersOnline = peerList ? peerList.filter((p) => p && p.status === "online").length : null;
    const syncRaw = pData && pData.config_sync && typeof pData.config_sync.status === "string" ? pData.config_sync.status : null;
    const syncMap = { in_sync: "In sync", fallback_active: "Fallback", stale: "Stale", unconfigured: "Not set up", offline: "Offline", refused: "Refused" };
    const tailNodes = connected && live && live.fleet && Array.isArray(live.fleet.nodes) ? live.fleet.nodes : null;
    const tailOnline = tailNodes ? tailNodes.filter((n) => n && n.online).length : null;
    const peersText = peerList ? peersOnline + "/" + peerList.length + " linked" : (tailNodes ? tailOnline + "/" + tailNodes.length + " tailnet" : "Unavailable");
    const hostTone = (ramPct != null && ramPct >= 90) || (cpuPct != null && cpuPct >= 95) ? "danger"
      : (ramPct != null && ramPct >= 80) || (cpuPct != null && cpuPct >= 85) ? "warn" : (ramPct != null || cpuPct != null ? "ok" : "unknown");
    const gq = connected && live && live.gate_queue && typeof live.gate_queue === "object" ? live.gate_queue : null;
    const gqAvail = Boolean(gq && gq.available !== false && (Array.isArray(gq.running) || Array.isArray(gq.queued)));
    const gateRun = gqAvail ? (Array.isArray(gq.running) ? gq.running.length : 0) : null;
    const gateQ = gqAvail ? (Array.isArray(gq.queued) ? gq.queued.length : 0) : null;
    const activePrompts = connected && live ? fwHomeCount(live.active_prompts) : null;
    const liveDelRaw = connected && live && live.delegates != null ? live.delegates : null, auxDelObj = liveAux && liveAux.delegates;
    const auxDelRaw = auxDelObj != null ? (Array.isArray(auxDelObj.delegates) ? auxDelObj.delegates : auxDelObj) : null;
    const delegates = liveDelRaw != null ? fwHomeActiveDelegates(liveDelRaw) : (auxDelRaw != null ? fwHomeActiveDelegates(auxDelRaw) : null);
    const appData = liveAux && liveAux.approvals && typeof liveAux.approvals === "object" ? liveAux.approvals : null;
    const reqs = appData && Array.isArray(appData.requests) ? appData.requests : null;
    const baseApprovals = reqs ? reqs.filter((r) => r && r.state === "waiting_for_input").length : null;
    const secretsList = connected && typeof window.__fwGetPendingSecrets === "function"
      ? window.__fwGetPendingSecrets() : (appData && Array.isArray(appData.secrets) ? appData.secrets : null);
    const secretsCount = Array.isArray(secretsList) ? secretsList.length : null;
    const t3Sec = appData && appData.t3 && typeof appData.t3 === "object" ? appData.t3 : null;
    const t3Unknown = Boolean(t3Sec && t3Sec.status !== "ok");
    const t3Count = t3Sec && t3Sec.status === "ok" && Array.isArray(t3Sec.items) ? t3Sec.items.length : null;
    const hasAppSrc = baseApprovals != null || secretsCount != null || t3Count != null;
    const approvals = t3Unknown || !hasAppSrc ? null : (baseApprovals || 0) + (secretsCount || 0) + (t3Count || 0);
    const prSnap = connected && live && live.open_prs && typeof live.open_prs === "object" ? live.open_prs : null;
    const prOk = Boolean(prSnap && prSnap.ok === true && Array.isArray(prSnap.items)), prView = prOk ? openPrView(prSnap) : null;
    const prConflicts = prOk ? prView.conflicts.length : null, prDrafts = prOk ? prView.recent.filter((p) => p && p.isDraft).length : null;
    const colabRt = (liveAux && liveAux.colab) || liveColabRt || null;
    const colabSt = colabRt && typeof colabRt.status === "string" ? colabRt.status.trim().toLowerCase() : "";
    const colabEntry = { running: ["Running", "ok"], starting: ["Starting", "warn"], stopping: ["Stopping", "warn"], stopped: ["Stopped", "unknown"], idle: ["Idle", "unknown"] }[colabSt];
    const colabTier = colabRt && colabRt.gpu_tier ? " · " + String(colabRt.gpu_tier).toUpperCase() : "";
    const llm = liveAux && liveAux.localLlm && typeof liveAux.localLlm === "object" ? liveAux.localLlm : null;
    const llmSt = llm && typeof llm.status === "string" ? llm.status.trim().toLowerCase() : "";
    const llmEntry = { running: ["Running", "ok"], starting: ["Starting", "warn"], stopped: ["Stopped", "unknown"] }[llmSt];
    const doc = liveAux && liveAux.doctor && typeof liveAux.doctor === "object" ? liveAux.doctor : null;
    const docLevels = doc ? ["memory", "disk"].map((k) => doc[k] && doc[k].level).filter(Boolean) : [];
    const docTone = docLevels.includes("critical") ? "danger" : docLevels.includes("warning") ? "warn" : (doc ? "ok" : "unknown");
    return {
      providers,
      fleet: {
        ramText: ramPct != null ? ramPct + "%" + (hw.ram.used_gb != null && hw.ram.total_gb != null ? " (" + hw.ram.used_gb + "/" + hw.ram.total_gb + "G)" : "") : "Unknown",
        cpuText: cpuPct != null ? cpuPct + "%" : "Unknown", peersText, syncText: syncRaw ? (syncMap[syncRaw] || syncRaw) : "Unknown", tone: hostTone,
        peersTone: peerList ? (peersOnline > 0 ? "ok" : "unknown") : (tailNodes ? (tailOnline > 0 ? "ok" : "unknown") : "unknown"),
      },
      workers: {
        activePrompts, delegates, approvals, promptsText: activePrompts != null ? String(activePrompts) : "Unknown",
        delegatesText: delegates != null ? String(delegates) : "Unknown", approvalsText: approvals != null ? String(approvals) : "Unknown",
      },
      prsGate: {
        prText: prOk ? prView.label + " open" : "Unavailable", prSub: prOk ? prConflicts + " conflicts · " + prDrafts + " drafts" : "PR telemetry unavailable",
        prTone: !prOk ? "unknown" : (prConflicts > 0 ? "danger" : "ok"), gateText: gqAvail ? gateRun + " running · " + gateQ + " queued" : "Unavailable",
        gateSub: gqAvail && gq.counts && typeof gq.counts.passed === "number" ? gq.counts.passed + " passed" : (gqAvail ? "Queue reachable" : "CORE gate unavailable"),
        gateTone: !gqAvail ? "unknown" : (gateRun > 0 ? "accent" : (gateQ > 0 ? "warn" : "ok")),
      },
      compute: {
        colabText: colabEntry ? (colabEntry[0] + (colabSt === "running" ? colabTier : "")) : "Unavailable", colabTone: colabEntry ? colabEntry[1] : "unknown",
        llmText: llmEntry ? (llmEntry[0] + (llm.model_name ? " · " + llm.model_name : "")) : "Unavailable", llmTone: llmEntry ? llmEntry[1] : "unknown",
        docText: docTone === "danger" ? "Critical pressure" : docTone === "warn" ? "Pressure warning" : (doc ? "Ready" : "Unavailable"), docTone,
      },
    };
  }
  function fwHomeEl(tag, cls, text) {
    const el = document.createElement(tag);
    if (cls) el.className = cls;
    if (text != null) el.textContent = String(text);
    return el;
  }
  function fwHomeIcon(d) {
    const ns = "http://www.w3.org/2000/svg", svg = document.createElementNS(ns, "svg"), p = document.createElementNS(ns, "path");
    const attrs = { viewBox: "0 0 24 24", width: "16", height: "16", fill: "none", stroke: "currentColor", "stroke-width": "1.8", "stroke-linecap": "round", "stroke-linejoin": "round" };
    Object.entries(attrs).forEach(([k, v]) => svg.setAttribute(k, v));
    svg.setAttribute("aria-hidden", "true"); p.setAttribute("d", d); svg.appendChild(p); return svg;
  }
  function fwHomeBadge(text, tone) { return fwHomeEl("span", "fw-hc-badge mono is-" + (tone || "unknown"), text); }
  function fwHomeRow(label, value, tone) {
    const row = fwHomeEl("div", "fw-hc-kv");
    row.append(fwHomeEl("span", "fw-hc-k", label), fwHomeEl("span", "fw-hc-v mono is-" + (tone || "neutral"), value));
    return row;
  }
  function fwHomeCard(title, sub, bodyNodes) {
    const card = fwHomeEl("article", "panel fw-hc-card"), head = fwHomeEl("div", "fw-hc-card-head");
    head.append(fwHomeEl("h2", "fw-hc-card-title", title));
    if (sub) head.append(fwHomeEl("span", "fw-hc-card-sub mono", sub));
    card.append(head, ...bodyNodes); return card;
  }
  const homeCockpitFingerprints = new WeakMap();
  function renderHomeCockpit(data) {
    const root = $("homeCockpit");
    if (!root || state.tab !== "home") return;
    const connected = Boolean(data && !liveFetchErr && !liveUsingCachedSnapshot && !fwDemoActive());
    const model = fwHomeCockpitModel(data, connected ? homeAuxState : null, connected), updated = $("homeCockpitUpdated");
    if (updated) {
      updated.textContent = fwDemoActive() ? "Demo mode" : liveFetchErr ? "Offline · retry pending"
        : (connected && data.generated_at ? "Updated " + fmtClockShort(data.generated_at) : "Waiting for live data");
    }
    // The model includes the quick-access approval count. Keep the timestamp outside this check.
    const fingerprint = JSON.stringify(model);
    if (homeCockpitFingerprints.get(root) === fingerprint) return;
    const quickSec = fwHomeEl("section", "fw-hc-section"), quickGrid = fwHomeEl("div", "fw-hc-quick-grid");
    quickSec.setAttribute("aria-label", "Quick access");
    const quickItems = typeof HOME_QUICK_ACCESS !== "undefined" && Array.isArray(HOME_QUICK_ACCESS) ? HOME_QUICK_ACCESS : [];
    const navHome = typeof navigateHomeTarget === "function" ? navigateHomeTarget : () => false;
    quickItems.forEach((item) => {
      const btn = fwHomeEl("button", "fw-hc-quick-btn"), ico = fwHomeEl("span", "fw-hc-quick-ico"), copy = fwHomeEl("span", "fw-hc-quick-copy");
      btn.type = "button"; btn.setAttribute("data-home-nav", item.id); ico.appendChild(fwHomeIcon(item.icon));
      copy.append(fwHomeEl("span", "fw-hc-quick-label", item.label), fwHomeEl("span", "fw-hc-quick-desc", item.desc));
      btn.append(ico, copy);
      if (item.id === "approvals" && model.workers.approvals > 0) btn.appendChild(fwHomeBadge(String(model.workers.approvals), "warn"));
      btn.addEventListener("click", () => navHome(item.id)); quickGrid.appendChild(btn);
    });
    quickSec.append(fwHomeEl("h2", "fw-hc-section-title", "Quick access"), quickGrid);
    const provBody = model.providers.map((p) => {
      const wrap = fwHomeEl("div", "fw-hc-meter"), top = fwHomeEl("div", "fw-hc-meter-top");
      const track = fwHomeEl("div", "fw-hc-track"), fill = fwHomeEl("div", "fw-hc-fill is-" + p.tone), meta = fwHomeEl("div", "fw-hc-meter-meta mono");
      top.append(fwHomeEl("span", "fw-hc-meter-name", p.label), fwHomeBadge(p.pace, p.tone));
      fill.style.width = p.primaryPct != null ? Math.max(2, Math.min(100, p.primaryPct)) + "%" : "0%"; track.appendChild(fill);
      meta.append(fwHomeEl("span", "", p.valText), fwHomeEl("span", "", p.resetText)); wrap.append(top, track, meta); return wrap;
    });
    const pulseGrid = fwHomeEl("section", "fw-hc-pulse-grid"); pulseGrid.setAttribute("aria-label", "Operational pulse");
    pulseGrid.append(
      fwHomeCard("Provider meters", "5h / 7d", provBody),
      fwHomeCard("Fleet & peer sync", "Hosts", [
        fwHomeRow("Host RAM", model.fleet.ramText, model.fleet.tone), fwHomeRow("Host CPU", model.fleet.cpuText, model.fleet.tone),
        fwHomeRow("Peers", model.fleet.peersText, model.fleet.peersTone), fwHomeRow("Config sync", model.fleet.syncText, model.fleet.peersTone),
      ]),
      fwHomeCard("Workers & approvals", "Live", [
        fwHomeRow("Active prompts", model.workers.promptsText, model.workers.activePrompts > 0 ? "accent" : (model.workers.activePrompts === 0 ? "neutral" : "unknown")),
        fwHomeRow("Delegates", model.workers.delegatesText, model.workers.delegates > 0 ? "accent" : (model.workers.delegates === 0 ? "neutral" : "unknown")),
        fwHomeRow("Pending approvals", model.workers.approvalsText, model.workers.approvals > 0 ? "warn" : (model.workers.approvals === 0 ? "ok" : "unknown")),
      ]),
      fwHomeCard("PRs & CORE gate", "Queue", [
        fwHomeRow("Open PRs", model.prsGate.prText, model.prsGate.prTone), fwHomeRow("PR health", model.prsGate.prSub, model.prsGate.prTone),
        fwHomeRow("CORE gate", model.prsGate.gateText, model.prsGate.gateTone), fwHomeRow("Gate summary", model.prsGate.gateSub, model.prsGate.gateTone),
      ]),
      fwHomeCard("Colab & local LLM", "Compute", [
        fwHomeRow("Colab GPU", model.compute.colabText, model.compute.colabTone),
        fwHomeRow("Local LLM", model.compute.llmText, model.compute.llmTone), fwHomeRow("Host Doctor", model.compute.docText, model.compute.docTone),
      ]),
    );
    root.replaceChildren(quickSec, pulseGrid);
    homeCockpitFingerprints.set(root, fingerprint);
  }
  async function fwHomeFetchJson(url) {
    const opts = { cache: "no-store", credentials: "same-origin" };
    if (typeof AbortSignal !== "undefined" && typeof AbortSignal.timeout === "function") opts.signal = AbortSignal.timeout(HOME_COCKPIT_TIMEOUT_MS);
    const res = await fetch(url, opts); return res.ok ? res.json().catch(() => null) : null;
  }
  async function refreshHomeCockpitAux(force) {
    if (document.hidden || state.tab !== "home" || fwDemoActive()) return null;
    if (homeAuxInFlight) return homeAuxInFlight;
    if (!force && homeAuxState.fetchedAtMs && Date.now() - homeAuxState.fetchedAtMs < HOME_COCKPIT_AUX_TTL_MS) return homeAuxState;
    homeAuxInFlight = (async () => {
      const skipColab = !force && window.__fwColabRuntime && window.__fwColabRuntime.status && window.__fwColabRuntime.status !== "unknown";
      const r = await import("/assets/generated/v1-routes.js").then((m) => m.V1_ROUTES).catch(() => ({}));
      const needDelegates = !Array.isArray(liveData && liveData.delegates);
      const fetchRoute = (url) => (url ? fwHomeFetchJson(url) : Promise.resolve(null));
      const [peers, approvals, delegates, colab, localLlm, doctor] = await Promise.allSettled([
        fetchRoute(r.getPeers), fetchRoute(r.getRuntimeRequests),
        needDelegates ? fetchRoute(r.getDelegates) : Promise.resolve(null),
        skipColab ? Promise.resolve(window.__fwColabRuntime) : fetchRoute(r.getColabStatus),
        fetchRoute(r.getLocalLlmStatus), fetchRoute(r.getDoctor),
      ]);
      homeAuxState.peers = peers.status === "fulfilled" ? peers.value : null;
      homeAuxState.approvals = approvals.status === "fulfilled" ? approvals.value : null;
      if (needDelegates) homeAuxState.delegates = delegates.status === "fulfilled" ? delegates.value : null;
      homeAuxState.colab = colab.status === "fulfilled" ? colab.value : null;
      homeAuxState.localLlm = localLlm.status === "fulfilled" ? localLlm.value : null;
      homeAuxState.doctor = doctor.status === "fulfilled" ? doctor.value : null;
      homeAuxState.fetchedAtMs = Date.now(); return homeAuxState;
    })().finally(() => { homeAuxInFlight = null; renderHomeCockpit(liveData); });
    return homeAuxInFlight;
  }
  window.fwHomeCockpit = {
    HOME_QUICK_ACCESS: typeof HOME_QUICK_ACCESS !== "undefined" ? HOME_QUICK_ACCESS : [],
    buildModel: fwHomeCockpitModel,
    navigate: typeof navigateHomeTarget === "function" ? navigateHomeTarget : () => false,
    render: renderHomeCockpit,
    refreshAux: refreshHomeCockpitAux,
  };
  if (typeof document !== "undefined" && typeof window !== "undefined") {
    const rBtn = $("homeCockpitRefreshBtn");
    if (rBtn && !rBtn.dataset.hcBound) {
      rBtn.dataset.hcBound = "1";
      rBtn.addEventListener("click", () => { void refreshHomeCockpitAux(true); if (typeof fetchLive === "function") void fetchLive(true); });
    }
    window.addEventListener?.("fw-tab-change", (e) => { if (e.detail && e.detail.tab === "home") { renderHomeCockpit(liveData); void refreshHomeCockpitAux(false); } });
    document.addEventListener?.("visibilitychange", () => { if (!document.hidden && state.tab === "home") void refreshHomeCockpitAux(false); });
    if (typeof fwVisibleInterval === "function") fwVisibleInterval(() => { if (state.tab === "home") void refreshHomeCockpitAux(false); }, HOME_COCKPIT_POLL_MS, HOME_COCKPIT_HIDDEN_POLL_MS);
    if (state.tab === "home") { renderHomeCockpit(liveData); void refreshHomeCockpitAux(false); }
  }

