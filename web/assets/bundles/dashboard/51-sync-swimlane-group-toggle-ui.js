  function syncSwimlaneGroupToggleUi() {
    const mode = normalizeSwimlaneGroupMode(swimlaneGroupMode);
    const projBtn = $("swimlaneModeProjectBtn");
    const provBtn = $("swimlaneModeProviderBtn");
    if (projBtn) {
      projBtn.classList.toggle("is-active", mode === "project");
      projBtn.setAttribute("aria-selected", String(mode === "project"));
    }
    if (provBtn) {
      provBtn.classList.toggle("is-active", mode === "provider");
      provBtn.setAttribute("aria-selected", String(mode === "provider"));
    }
    if ($("swimlaneModeHint")) {
      $("swimlaneModeHint").textContent = mode === "project" ? "Grouped by product lane" : "Grouped by provider window";
    }
    if ($("liveSwimlaneAxisTitle")) {
      $("liveSwimlaneAxisTitle").textContent = mode === "project" ? "Project Lane" : "Provider Lane";
    }
  }

  function setSwimlaneGroupMode(nextMode, opts) {
    swimlaneGroupMode = normalizeSwimlaneGroupMode(nextMode);
    syncSwimlaneGroupToggleUi();
    if (liveData) {
      renderLiveSwimlanes(liveData);
    }
    if (!(opts && opts.skipSave)) {
      saveLivePrefs();
    }
  }

  async function toggleLiveHook(hookKey, nextEnabled, triggerBtn) {
    if (!hookKey || hooksToggleInFlight[hookKey]) return;
    if (liveFetchErr || liveUsingCachedSnapshot ||
        !guardModules(liveData?.hooks).some(m => m.key === hookKey)) return;
    hooksToggleInFlight[hookKey] = true;
    const prevEnabled = !nextEnabled;
    if (triggerBtn) {
      triggerBtn.classList.add("is-busy");
      triggerBtn.setAttribute("aria-checked", String(!!nextEnabled));
    }
    try {
      const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
      const resp = await fetch(V1_ROUTES.postHookModulesToggle, {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        cache: "no-store",
        body: JSON.stringify({ key: hookKey, enabled: !!nextEnabled })
      });
      let body = null;
      try { body = await resp.json(); } catch (_) {}
      if (!resp.ok || !body || !body.ok || !body.hooks) {
        const errMsg = (body && body.error) ? body.error : ("HTTP " + resp.status);
        throw new Error(errMsg);
      }
      if (!liveData) liveData = {};
      liveData.hooks = body.hooks;
      guardSaveErrors.delete(hookKey);
      liveRenderFp.snapshot = liveRenderFp.safety = null;
      renderSafety();
      const mod = (body.hooks.modules || []).find((m) => m.key === hookKey);
      if (!mod || mod.enabled !== nextEnabled || body.hooks.available !== true) {
        showToast("Guard preference saved. Current settings unavailable.");
        return;
      }
      const label = mod.label || hookKey;
      showToast(label + " preference saved. Enforcement unverified.");
    } catch (err) {
      if (triggerBtn) {
        triggerBtn.setAttribute("aria-checked", String(!!prevEnabled));
      }
      const message = "Hook toggle failed: " + String(err?.message || err);
      guardSaveErrors.set(hookKey, { message, nextEnabled });
      renderSafety();
      showToast(message);
    } finally {
      delete hooksToggleInFlight[hookKey];
      if (triggerBtn) {
        triggerBtn.classList.remove("is-busy");
      }
    }
  }

  function fmtDurShort(sec) {
    if (sec == null || !isFinite(sec) || sec < 0) return "—";
    const s = Math.round(sec);
    if (s < 60) return s + "s";
    const m = Math.floor(s / 60);
    if (m < 60) return m + "m " + (s % 60) + "s";
    const h = Math.floor(m / 60);
    if (h < 24) return h + "h " + (m % 60) + "m";
    const d = Math.floor(h / 24);
    return d + "d " + (h % 24) + "h";
  }

  function fmtClockShort(iso) {
    if (!iso) return "—";
    try {
      const dt = new Date(iso);
      if (isNaN(dt.getTime())) return String(iso).slice(11, 16) || String(iso);
      return dt.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
    } catch (_) {
      return String(iso);
    }
  }

  function fmtEtaMins(sec) {
    if (sec == null || !isFinite(sec) || sec < 0) return "—";
    const s = Math.round(sec);
    if (s < 60) return "<1m";
    const m = Math.round(s / 60);
    if (m < 90) return m + "m";
    const h = Math.floor(m / 60);
    const remM = m % 60;
    return remM === 0 ? (h + "h") : (h + "h " + remM + "m");
  }

  function fmtEtaRange(p50s, p80s) {
    if (p50s == null || p80s == null || !isFinite(p50s) || !isFinite(p80s)) return "—";
    const m1 = Math.max(1, Math.round(p50s / 60));
    const m2 = Math.max(m1, Math.round(p80s / 60));
    if (m2 < 90) {
      return m1 === m2 ? ("~" + m1 + "m") : ("~" + m1 + "–" + m2 + "m");
    }
    return "~" + fmtEtaMins(p50s) + "–" + fmtEtaMins(p80s);
  }

  function fmtEtaClock12(iso) {
    if (!iso) return "—";
    try {
      const dt = new Date(iso);
      if (isNaN(dt.getTime())) return fmtClockShort(iso);
      return dt.toLocaleTimeString("en-US", { hour: "numeric", minute: "2-digit", hour12: true });
    } catch (_) {
      return fmtClockShort(iso);
    }
  }

  function fmtEtaClockRange(iso1, iso2) {
    if (!iso1 || !iso2) return "—";
    const a = fmtEtaClock12(iso1);
    const b = fmtEtaClock12(iso2);
    const mA = a.match(/^(.+)\s+(AM|PM)$/i);
    const mB = b.match(/^(.+)\s+(AM|PM)$/i);
    if (mA && mB && mA[2].toUpperCase() === mB[2].toUpperCase()) {
      return mA[1] + "–" + mB[1] + " " + mB[2].toUpperCase();
    }
    return a + "–" + b;
  }

  function fmtEtaConfPill(est) {
    if (!est) return '<span class="eta-conf-pill is-est">Est.</span>';
    if (est.calibrated && est.n > 0) {
      return '<span class="eta-conf-pill is-cal">Calibrated · n=' + escapeHtml(est.n) + '</span>';
    }
    return '<span class="eta-conf-pill is-est">' + escapeHtml(est.confidence || "Est.") + (est.n > 0 ? (' · n=' + escapeHtml(est.n)) : '') + '</span>';
  }

  function fmtDateTimeShort(iso) {
    if (!iso) return "—";
    try {
      const dt = new Date(iso);
      if (isNaN(dt.getTime())) return String(iso);
      return dt.toLocaleDateString([], { month: "short", day: "numeric" }) + " " +
        dt.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit", hour12: false });
    } catch (_) {
      return String(iso);
    }
  }

  function fmtBytes(b) {
    if (b == null || !isFinite(b)) return "—";
    if (b < 1024) return b + " B";
    if (b < 1024 * 1024) return (b / 1024).toFixed(1) + " KB";
    return (b / (1024 * 1024)).toFixed(2) + " MB";
  }

  function fmtPctOrUnknown(val) {
    if (val == null || !isFinite(Number(val))) return "Unknown";
    return Number(val).toFixed(1).replace(/\.0$/, "") + "%";
  }

  function buildLiveProviders(data) {
    // Normalize native Rust fw-daemon /v1/live (status.meters.*) into UI providers shape.
    // Note: /v1/live also includes provider config entries under data.providers.{claude,codex,...}
    // without live meter fields (ok/weekly_pct/session_pct), so check for meter hydration rather
    // than mere key existence and merge into any existing config object.
    const existingProvs = (data && data.providers && typeof data.providers === "object") ? data.providers : {};
    const claudeHasMeter = Boolean(existingProvs.claude && (
      typeof existingProvs.claude.ok === "boolean" ||
      existingProvs.claude.weekly_pct != null ||
      existingProvs.claude.session_pct != null
    ));
    if (data && data.status && data.status.meters && !claudeHasMeter) {
      const st = data.status;
      const m = st.meters || {};
      const nowEpoch = Date.now() / 1000;
      const elapsedPct = (resetsEpoch, winSec) => {
        if (!resetsEpoch || !winSec) return null;
        const left = Math.max(0, resetsEpoch - nowEpoch);
        return Math.max(0, Math.min(100, ((winSec - left) / winSec) * 100));
      };
      const cm = m.claude || {};
      const xm = m.codex || {};
      const gm = m.gemini || {};
      const CODEX_FIVE_HOUR_MIN = 300;
      const CODEX_WEEKLY_MIN = 10080;
      const codexWindowSlot = (entry, minutes) => {
        if (!entry || typeof entry !== "object") return null;
        const primarySecondary = [entry.primary, entry.secondary];
        const hits = primarySecondary.filter(
          (w) => w && typeof w === "object" && w.window_min != null && Number.isFinite(Number(w.window_min)) && Number(w.window_min) === minutes
        );
        if (hits.length === 1) return hits[0];
        if (hits.length > 1) return null;
        const hasTypedSlot = primarySecondary.some(
          (w) => w && typeof w === "object" && w.window_min != null && Number.isFinite(Number(w.window_min))
        );
        if (hasTypedSlot) return null;
        const alias = minutes === CODEX_FIVE_HOUR_MIN ? entry.five_hour : (minutes === CODEX_WEEKLY_MIN ? entry.weekly : null);
        return (alias && typeof alias === "object" && (alias.window_min == null || Number(alias.window_min) === minutes)) ? alias : null;
      };
      const codexWinPct = (w) => {
        if (!w || typeof w !== "object" || w.reset_passed === true) return null;
        if (w.pct == null || w.pct === "") return null;
        const p = Number(w.pct);
        if (!Number.isFinite(p) || p < 0 || p > 100) return null;
        if (w.resets_at_epoch != null && Number.isFinite(Number(w.resets_at_epoch)) && Number(w.resets_at_epoch) <= nowEpoch) return null;
        return p;
      };
      const xmFiveWin = codexWindowSlot(xm, CODEX_FIVE_HOUR_MIN);
      const xmWeekWin = codexWindowSlot(xm, CODEX_WEEKLY_MIN);
      const xmWeeklyOnly = xm.five_hour_applicable === false;
      const xmFivePct = xmWeeklyOnly ? null : codexWinPct(xmFiveWin);
      const xmWeekPct = codexWinPct(xmWeekWin);
      const topColab = (data.colab && typeof data.colab === "object" && (data.colab.ok || data.colab.total_cu != null || data.colab.remaining_cu != null || data.colab.banked_cu != null))
        ? Object.assign({ ok: true }, data.colab)
        : null;
      data.providers = Object.assign({}, existingProvs, {
        status_available: true,
        snapshot_at: st.snapshot_at,
        updated_at: st.updated_at,
        level: st.level || "OK",
        pace_line: st.pace_line || "",
        claude: Object.assign({}, existingProvs.claude || {}, {
          ok: Boolean(cm.ok),
          source: cm.source || "statusline",
          checked_at: cm.checked_at,
          stale: Boolean(cm.stale),
          error: cm.error || null,
          last_ok: cm.last_ok || null,
          last_error: cm.last_error || null,
          as_of: cm.as_of,
          age_min: cm.age_min,
          session_pct: cm.five_hour ? cm.five_hour.pct : st.session_pct,
          session_resets_at: cm.five_hour ? cm.five_hour.resets_at : null,
          session_left_s: cm.five_hour && cm.five_hour.resets_at_epoch ? Math.max(0, Math.round(cm.five_hour.resets_at_epoch - nowEpoch)) : null,
          session_elapsed_pct: cm.five_hour ? elapsedPct(cm.five_hour.resets_at_epoch, 5 * 3600) : null,
          session_window: st.session_window,
          weekly_pct: cm.seven_day ? cm.seven_day.pct : st.weekly_pct,
          weekly_resets_at: cm.seven_day ? cm.seven_day.resets_at : st.reset,
          weekly_left_s: cm.seven_day && cm.seven_day.resets_at_epoch ? Math.max(0, Math.round(cm.seven_day.resets_at_epoch - nowEpoch)) : null,
          weekly_elapsed_pct: st.weekly_elapsed_pct != null ? st.weekly_elapsed_pct : (cm.seven_day ? elapsedPct(cm.seven_day.resets_at_epoch, 7 * 86400) : null),
          weekly_left_m: st.weekly_left_m,
          level: st.level || "OK"
        }),
        codex: Object.assign({}, existingProvs.codex || {}, {
          ok: Boolean(xm.ok),
          source: xm.source || "app-server",
          plan_type: xm.plan_type || "live",
          stale: Boolean(xm.stale),
          checked_at: xm.checked_at,
          error: xm.error || null,
          last_ok: xm.last_ok || null,
          last_error: xm.last_error || null,
          as_of: xm.as_of,
          five_hour_applicable: typeof xm.five_hour_applicable === "boolean" ? xm.five_hour_applicable : null,
          has_session_window: !xmWeeklyOnly && xmFivePct != null,
          session_pct: xmFivePct,
          session_resets_at: xmFivePct != null && xmFiveWin ? (xmFiveWin.resets_at || null) : null,
          session_left_s: xmFivePct != null && xmFiveWin && xmFiveWin.resets_at_epoch ? Math.max(0, Math.round(xmFiveWin.resets_at_epoch - nowEpoch)) : null,
          session_elapsed_pct: xmFivePct != null && xmFiveWin ? elapsedPct(xmFiveWin.resets_at_epoch, CODEX_FIVE_HOUR_MIN * 60) : null,
          weekly_pct: xmWeekPct,
          weekly_resets_at: xmWeekPct != null && xmWeekWin ? (xmWeekWin.resets_at || null) : null,
          weekly_left_s: xmWeekPct != null && xmWeekWin && xmWeekWin.resets_at_epoch ? Math.max(0, Math.round(xmWeekWin.resets_at_epoch - nowEpoch)) : null,
          weekly_elapsed_pct: xmWeekPct != null && xmWeekWin ? elapsedPct(xmWeekWin.resets_at_epoch, CODEX_WEEKLY_MIN * 60) : null
        }),
        gemini: Object.assign({}, existingProvs.gemini || existingProvs.antigravity || {}, {
          ok: Boolean(gm.ok),
          source: gm.source || "agy_cli",
          stale: Boolean(gm.stale),
          as_of: gm.as_of,
          error: gm.error || null,
          last_ok: gm.last_ok || null,
          last_error: gm.last_error || null,
          checked_at: gm.checked_at || gm.as_of,
          session_pct: gm.primary ? gm.primary.pct : null,
          session_resets_at: gm.primary ? gm.primary.resets_at : null,
          session_left_s: gm.primary && gm.primary.resets_at_epoch ? Math.max(0, Math.round(gm.primary.resets_at_epoch - nowEpoch)) : null,
          session_elapsed_pct: gm.primary ? elapsedPct(gm.primary.resets_at_epoch, (gm.primary.window_min || 300) * 60) : null,
          weekly_pct: gm.secondary ? gm.secondary.pct : null,
          weekly_resets_at: gm.secondary ? gm.secondary.resets_at : null,
          weekly_left_s: gm.secondary && gm.secondary.resets_at_epoch ? Math.max(0, Math.round(gm.secondary.resets_at_epoch - nowEpoch)) : null,
          weekly_elapsed_pct: gm.secondary ? elapsedPct(gm.secondary.resets_at_epoch, (gm.secondary.window_min || 10080) * 60) : null
        }),
        colab: Object.assign({}, existingProvs.colab || {}, topColab || {}, window.__fwColabPacingCache || {})
      });
    }
    if (data && window.__fwColabPacingCache && (!data.providers || !data.providers.colab || !data.providers.colab.ok)) {
      data.providers = Object.assign({}, data.providers || {}, { colab: window.__fwColabPacingCache });
    }
    if (!window.__fwColabPacingFetching && (!window.__fwColabPacingCache || (Date.now() - (window.__fwColabPacingAt || 0)) > 25000)) {
        window.__fwColabPacingFetching = true;
        fetch("/v1/colab/pacing").then((r) => (r.ok ? r.json() : null)).then((j) => {
          window.__fwColabPacingCache = window.FWModelPanel.pacing(j?.colab || j);
          if (window.__fwColabPacingCache) {
              window.__fwColabPacingAt = Date.now();
              if (window.liveData && typeof buildLiveProviders === "function") {
                try {
                  window.liveData.providers.colab = window.__fwColabPacingCache;
                  state.providers = buildLiveProviders(window.liveData);
                  if (typeof renderOverviewProviders === "function") renderOverviewProviders();
                  if (typeof renderCustomizeProviders === "function") renderCustomizeProviders();
                } catch (_) {}
              }
          }
        }).catch(() => { window.__fwColabPacingCache = null; }).finally(() => { window.__fwColabPacingFetching = false; });
      }
