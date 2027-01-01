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
