  function computeLiveLeftSec(resetsAtIso, fallbackLeftS) {
    if (resetsAtIso) {
      const targetMs = Date.parse(resetsAtIso);
      if (isFinite(targetMs)) {
        return Math.max(0, Math.round((targetMs - Date.now()) / 1000));
      }
    }
    if (fallbackLeftS != null && isFinite(Number(fallbackLeftS))) {
      return Math.max(0, Math.round(Number(fallbackLeftS)));
    }
    return null;
  }

  function updateProGuideCountdown() {
    const el = $("proGuideCountdown");
    if (!el || !liveData) return;
    const claude = (liveData.providers && liveData.providers.claude) || {};
    if (!claude.ok || claude.session_pct == null) {
      el.textContent = "";
      el.classList.add("is-empty");
      return;
    }
    const leftSec = computeLiveLeftSec(claude.session_resets_at, claude.session_left_s);
    if (leftSec == null) {
      el.textContent = "";
      el.classList.add("is-empty");
      return;
    }
    const nextText = leftSec > 0 ? ("resets in " + fmtDurShort(leftSec)) : "resetting now";
    if (el.textContent !== nextText) el.textContent = nextText;
    el.classList.remove("is-empty");
  }

  function renderProGuidance(data) {
    const card = $("proGuidanceCard");
    if (!card || !data) return;

    const provs = data.providers || {};
    const claude = provs.claude || {};
    const codex = provs.codex || {};
    const gemini = provs.gemini || {};

    const cOk = !!(claude.ok && claude.session_pct != null);
    const c5 = cOk ? Number(claude.session_pct) : null;
    const c7 = (claude.ok && claude.weekly_pct != null) ? Number(claude.weekly_pct) : null;
    const c7Exp = (claude.weekly_elapsed_pct != null && isFinite(Number(claude.weekly_elapsed_pct)))
      ? Number(claude.weekly_elapsed_pct)
      : null;
    const c7Delta = (c7 != null && c7Exp != null) ? (c7 - c7Exp) : null;
    const cLevel = String(claude.level || provs.level || "unknown").toUpperCase();
    const resetClock = claude.session_resets_at ? fmtClockShort(claude.session_resets_at) : null;

    const xOk = !!(codex.ok && codex.weekly_pct != null);
    const x7 = xOk ? Number(codex.weekly_pct) : null;
    const gOk = !!(gemini.ok && (gemini.weekly_pct != null || gemini.session_pct != null));
    const gVal = gOk ? Number(gemini.weekly_pct != null ? gemini.weekly_pct : gemini.session_pct) : null;

    let stateCls = "is-ok";
    let pillText = "ON PACE";
    let headline = "ON PACE · Ready to dispatch";
    let sub = "";

    if (!cOk) {
      stateCls = "is-unknown";
      pillText = "UNKNOWN";
      headline = "UNKNOWN · Check telemetry";
      sub = xOk
        ? ("Claude meter unavailable (Unknown ≠ 0%). Codex is at " + fmtPctOrUnknown(x7) + " — verify usage daemon before launching Claude.")
        : "Provider telemetry unavailable (Unknown ≠ 0%). Verify usage-ledger daemon before dispatching.";
    } else if (cLevel === "STOP" || c5 >= 99) {
      stateCls = "is-stop";
      pillText = "STOP";
      headline = resetClock
        ? ("STOP · Pause Claude until " + resetClock)
        : "STOP · Pause Claude launches";
      sub = (xOk && x7 < 90)
        ? ("Use Codex (" + fmtPctOrUnknown(x7) + ") or local Bonsai until Claude resets.")
        : (xOk
            ? ("Codex is also high (" + fmtPctOrUnknown(x7) + ") — hold cloud launches or use local Bonsai until Claude resets.")
            : "Hold new Claude launches and use local Bonsai until Claude resets.");
    } else if (cLevel === "WARN" || cLevel === "SLOW" || c5 >= 80 || (c7Delta != null && c7Delta >= 5)) {
      stateCls = "is-warn";
      pillText = "SLOW";
      headline = (c5 >= 80)
        ? ("SLOW · Claude 5h at " + fmtPctOrUnknown(c5) + (resetClock ? (" · resets " + resetClock) : ""))
        : ("SLOW · Weekly ahead by +" + c7Delta.toFixed(1) + " pts");
      sub = (xOk && x7 < 80)
        ? ("Use Codex (" + fmtPctOrUnknown(x7) + ") or local Bonsai for routine lanes to protect Claude headroom.")
        : "Trim parallel Claude launches to stay under even-pace ceiling before reset.";
    } else {
      stateCls = "is-ok";
      pillText = "ON PACE";
      headline = "ON PACE · Ready to dispatch";
      sub = xOk
        ? ("Claude 5h is " + fmtPctOrUnknown(c5) + " and Codex 7d is " + fmtPctOrUnknown(x7) + " — healthy headroom for normal lanes.")
        : ("Claude 5h is " + fmtPctOrUnknown(c5) + " with healthy headroom for normal lanes.");
    }

    card.classList.remove("is-stop", "is-warn", "is-ok", "is-unknown");
    card.classList.add(stateCls);

    if ($("proGuidePill")) {
      $("proGuidePill").textContent = pillText;
      $("proGuidePill").className = "guidance-pill " + stateCls;
    }
    if ($("proGuidanceText")) $("proGuidanceText").textContent = headline;
    if ($("proGuideSub")) $("proGuideSub").textContent = sub;
    if ($("proGuideMinSummary")) $("proGuideMinSummary").textContent = headline;
    if ($("proGuideRawText")) {
      $("proGuideRawText").textContent = provs.pace_line || "No raw pace line reported by /v1/live.";
    }

    updateProGuideCountdown();

    const chipsHost = $("proGuideChips");
    if (chipsHost) {
      const chips = [];

      // Chip 1: 5h Session
      const c5Tone = !cOk ? "" : (cLevel === "STOP" || c5 >= 95 ? "is-danger" : (c5 >= 80 ? "is-amber" : "is-ok"));
      const c5Val = cOk
        ? (fmtPctOrUnknown(c5) + (resetClock ? (" · resets " + resetClock) : ""))
        : "Unknown";
      chips.push({ tone: c5Tone, label: "5h Session:", val: c5Val });

      // Chip 2: 7d Weekly
      const c7Tone = c7 == null ? "" : (c7 >= 95 ? "is-danger" : ((c7Delta != null && c7Delta >= 3) || c7 >= 80 ? "is-amber" : "is-ok"));
      const c7Val = c7 != null
        ? (fmtPctOrUnknown(c7) + (c7Delta != null ? (" (" + (c7Delta >= 0 ? "+" : "") + c7Delta.toFixed(1) + " pts)") : ""))
        : "Unknown";
      chips.push({ tone: c7Tone, label: "7d Weekly:", val: c7Val });

      // Chip 3: Codex (or Gemini fallback)
      if (xOk) {
        const xPace = x7 >= 95 ? "Hold" : (x7 >= 85 ? "Slow" : "Auto");
        const xTone = x7 >= 90 ? "is-danger" : (x7 >= 75 ? "is-amber" : "is-accent");
        chips.push({ tone: xTone, label: "Codex:", val: fmtPctOrUnknown(x7) + " (" + xPace + ")" });
      } else if (gOk) {
        chips.push({ tone: "is-ok", label: "Gemini:", val: fmtPctOrUnknown(gVal) + " (Auto)" });
      } else {
        chips.push({ tone: "", label: "Gemini:", val: "Unknown" });
      }

      chipsHost.innerHTML = chips.map((ch) =>
        '<span class="guidance-chip ' + escapeHtml(ch.tone) + '">' +
          '<span class="guidance-chip-dot" aria-hidden="true"></span>' +
          '<span class="guidance-chip-label">' + escapeHtml(ch.label) + '</span>' +
          '<span class="guidance-chip-val">' + escapeHtml(ch.val) + '</span>' +
        '</span>'
      ).join("");
    }
  }

  function updateLiveHeaderStatus() {
    if (fwDemoActive()) {
      const badge = $("demoBrandBadge");
      if (badge && badge.textContent !== "DEMO MODE") badge.textContent = "DEMO MODE";
      return;
    }
    const stale = !liveLastOkMs || Date.now() - liveLastOkMs > LIVE_STALE_MS;
    const hold = Boolean(stale || liveUsingCachedSnapshot || liveFetchErr || !liveData);
    if (quotaOnHold !== hold) {
      quotaOnHold = hold;
      renderMaximizeUsage();
    }
    window.__fwRefreshOrchPipeline?.();
    updateProGuideCountdown();
    updateTailscaleReconnectPill();
    const badge = $("demoBrandBadge");
    const ageEl = $("liveRefreshAge");
    if (ageEl) {
      if (liveUsingCachedSnapshot && !liveLastOkMs) {
        ageEl.textContent = liveCachedSavedAtMs ? formatCachedAgeLabel(liveCachedSavedAtMs).replace(/^Cached\s+/i, "") : "cached";
      } else if (!liveLastOkMs) {
        ageEl.textContent = liveFetchErr ? "RETRY" : "…";
      } else {
        const ageS = Math.max(0, Math.round((Date.now() - liveLastOkMs) / 1000));
        if (ageEl.textContent !== ageS + "s") ageEl.textContent = ageS + "s";
      }
    }
    if (badge) {
      const cached = liveUsingCachedSnapshot || (liveFetchErr && liveData);
      const stopped = !cached && liveData && String(liveData.providers?.level || "").toUpperCase() === "STOP";
      const label = cached ? "CACHED" : !liveData ? (liveFetchErr ? "RECONNECTING" : "CONNECTING")
        : stopped ? "LIVE · STOP" : stale ? "LIVE · STALE" : "LIVE";
      if (badge.textContent !== label) badge.textContent = label;
      badge.classList.toggle("is-warn", !stopped && label !== "LIVE");
      badge.classList.toggle("is-err", Boolean(stopped));
      const count = $("overviewProvidersCount");
      if (cached && count && (liveLastOkMs || liveCachedSavedAtMs)) {
        const age = formatCachedAgeLabel(liveLastOkMs || liveCachedSavedAtMs);
        if (count.textContent !== age) count.textContent = age;
      }
    }
  }

  function hydrateFromLive(data, opts) {
    if (fwDemoActive() || fwSyntheticSnapshot(data)) return;
    // The header timer tracks poll freshness independently of rendered content.
    // A background pass must never count as a completed foreground render.
    const forceRender = !!(opts && opts.force);
    const background = !forceRender && shouldSkipBackgroundHydrate();
    const prItemsSnap = openPrView(data?.open_prs);
    const applied = liveRenderFp.applied;
    liveRenderFp.applied = null;
    if (!forceRender && opts?.unchanged && opts.retained && applied?.retained === opts.retained
        && liveData === data && window.liveData === data && window.__fwLiveSnapshot === data
        && liveRenderFp.snapshot && applied.snapshot === liveRenderFp.snapshot
        && applied.epoch === window.__fwLivePollEpoch && applied.mode === state.mode
        && applied.background === background && applied.recent === prItemsSnap.recent.length) {
      updateLiveHeaderStatus();
      liveRenderFp.applied = applied;
      return false;
    }
    const { generated_at, snapshot_age_s, ...content } = data;
    const snapFp = JSON.stringify([state.mode, background, prItemsSnap.recent.length, content]);
    liveData = data;
    window.liveData = window.__fwLiveSnapshot = data;
    function markApplied() {
      liveRenderFp.snapshot = snapFp;
      if (opts?.retained) {
        liveRenderFp.applied = { retained: opts.retained, epoch: window.__fwLivePollEpoch, mode: state.mode,
          background, recent: prItemsSnap.recent.length, snapshot: snapFp };
      }
    }
    if (!forceRender && liveRenderFp.snapshot === snapFp) {
      markApplied();
      return false;
    }
    hydrateDelegatePreference(data?.toggles);
    ossSwitch.hydrate(data?.toggles);
    renderFallbackModels(data);
    if (background) {
      updateLiveHeaderStatus();
      markApplied();
      return;
    }
    try { if (window.fwUx5 && typeof window.fwUx5.onLive === "function") window.fwUx5.onLive(data); } catch (_) {}
    if (data && data.rag && typeof data.rag === "object") {
      window.__fwLastLiveRag = data.rag;
      if (window.FW_RAG_VISUAL && typeof window.FW_RAG_VISUAL.setLiveRag === "function") {
        window.FW_RAG_VISUAL.setLiveRag(data.rag);
      }
    }

    if (forceRender) {
      invalidateLiveRenderFingerprints("all");
    }
    const uiSnap = capturePollUiState();
