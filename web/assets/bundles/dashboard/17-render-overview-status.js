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

