  /* ── High-Signal Home Operational Cockpit (fail-closed, XSS-safe DOM) ── */
  const HOME_COCKPIT_AUX_TTL_MS = 15000, HOME_COCKPIT_POLL_MS = 30000;
  const HOME_COCKPIT_HIDDEN_POLL_MS = 120000, HOME_COCKPIT_TIMEOUT_MS = 8000;
  const homeAuxState = (window.__fwHomeCockpitAux = window.__fwHomeCockpitAux || {
    peers: null, approvals: null, delegates: null, colab: null, localLlm: null, doctor: null, fetchedAtMs: 0,
  });
  let homeAuxInFlight = null;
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
