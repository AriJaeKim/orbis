  function loadMinimizedState() {
    const prefs = readLivePrefs();
    if (prefs && prefs.minimizedPanels && typeof prefs.minimizedPanels === "object" && !Array.isArray(prefs.minimizedPanels)) {
      minimizedMap = {};
      Object.keys(prefs.minimizedPanels).forEach((id) => {
        if (typeof id === "string" && id && prefs.minimizedPanels[id]) minimizedMap[id] = true;
      });
      return;
    }
    if (prefs && Array.isArray(prefs.min)) {
      minimizedMap = {};
      prefs.min.forEach((id) => {
        if (typeof id === "string" && id) minimizedMap[id] = true;
      });
      return;
    }
    try {
      const raw = window.localStorage.getItem(MINIMIZED_STORAGE_KEY);
      if (!raw) { minimizedMap = {}; return; }
      const parsed = JSON.parse(raw);
      minimizedMap = (parsed && typeof parsed === "object") ? parsed : {};
    } catch (_) {
      minimizedMap = {};
    }
  }

  function saveMinimizedState() {
    try {
      window.localStorage.setItem(MINIMIZED_STORAGE_KEY, JSON.stringify(minimizedMap));
    } catch (_) {
      // Ignore quota/storage errors
    }
    saveLivePrefs();
  }

  function applyMinimizedState(root) {
    const scope = root || document;
    scope.querySelectorAll("[data-min-id]").forEach((box) => {
      const id = box.getAttribute("data-min-id");
      const isMin = !!minimizedMap[id];
      box.classList.toggle("is-minimized", isMin);
      box.querySelectorAll('.fw-min-btn[data-min-target="' + id + '"]').forEach((btn) => {
        btn.setAttribute("aria-expanded", String(!isMin));
        btn.textContent = isMin ? "+" : "\u2212";
      });
    });
  }

  function toggleMinimizedBox(targetId) {
    if (!targetId) return;
    const next = !minimizedMap[targetId];
    if (next) {
      minimizedMap[targetId] = true;
    } else {
      delete minimizedMap[targetId];
    }
    saveMinimizedState();
    applyMinimizedState(document);
    document.dispatchEvent(new CustomEvent("fw-min-change", { detail: { id: targetId, minimized: next } }));
    if (!next && targetId === "orbit-stage") {
      window.setTimeout(() => {
        window.dispatchEvent(new Event("resize"));
      }, 40);
    }
  }

  function markOrbitGuideSeen() {
    try {
      window.localStorage.setItem(ORBIT_GUIDE_SEEN_KEY, "1");
    } catch (_) {}
    const tip = $("orbGuideTipChip");
    if (tip) tip.classList.add("is-hidden");
  }

  function setOrbitGuideActiveTab(section) {
    const isLegend = section === "legend";
    const tabCtrl = $("orbGuideTabControls");
    const tabLeg = $("orbGuideTabLegend");
    if (tabCtrl) {
      tabCtrl.classList.toggle("is-active", !isLegend);
      tabCtrl.setAttribute("aria-selected", String(!isLegend));
    }
    if (tabLeg) {
      tabLeg.classList.toggle("is-active", isLegend);
      tabLeg.setAttribute("aria-selected", String(isLegend));
    }
  }

  function scrollOrbitGuideTo(section) {
    setOrbitGuideActiveTab(section);
    const body = $("orbGuideBody");
    const target = section === "legend" ? $("orbGuideLegendSection") : $("orbGuideControlsSection");
    if (!body) return;
    if (section === "controls" || !target) {
      body.scrollTop = 0;
    } else if (target.scrollIntoView) {
      target.scrollIntoView({ behavior: "smooth", block: "start" });
    }
  }

  function openOrbitGuideModal(section) {
    const bd = $("orbGuideBackdrop");
    if (!bd) return;
    window.__fwOpenRightDrawer?.("orbit-guide");
    markOrbitGuideSeen();
    const targetSection = section === "legend" ? "legend" : "controls";
    setOrbitGuideActiveTab(targetSection);
    window.requestAnimationFrame(() => {
      scrollOrbitGuideTo(targetSection);
    });
  }

  function closeOrbitGuideModal() {
    const bd = $("orbGuideBackdrop");
    if (!bd) return;
    if (!bd.hidden) window.__fwCloseRightDrawer?.();
  }

  function initPass8Ui() {
    loadMinimizedState();
    minimizedMap["overview-prompt-console"] = true;
    applyMinimizedState(document);
    applyGuideDismissedState();

    // Overview Pro GUIDE banner dismiss (×)
    if ($("dismissProGuideBtn")) {
      $("dismissProGuideBtn").addEventListener("click", (e) => {
        e.stopPropagation();
        setGuideDismissed(true);
        showToast("Guide banner dismissed · Restore in Customize Fleet Watch");
      });
    }

    // Delegated minimize/expand toggle:
    // - Clicking any .fw-min-btn (−/+) toggles its target panel
    // - Clicking anywhere on a minimized panel opens/expands it ("click on it")
    // - Clicking the header bar of an expanded panel minimizes it (ignoring interactive child controls)
    const MIN_INTERACTIVE_SEL = 'button:not(.fw-min-btn), a, input, select, textarea, label, summary, [role="switch"], [role="tab"]';
    const MIN_HEADER_SEL = ".panel-head, .swimlane-eta-head, .orb-sim-head, .kpi-box-head, .guidance-head, .simple-status-eyebrow, .orb-panel-head, " +
      ".orb-stage-header-bar, .composer-head, .machine-min-head";
    document.addEventListener("click", (e) => {
      const btn = e.target.closest(".fw-min-btn[data-min-target]");
      if (btn) {
        e.stopPropagation();
        toggleMinimizedBox(btn.getAttribute("data-min-target"));
        return;
      }
      if (e.target.closest(MIN_INTERACTIVE_SEL)) return;
      const box = e.target.closest("[data-min-id]");
      if (!box) return;
      const targetId = box.getAttribute("data-min-id");
      if (!targetId) return;
      if (box.classList.contains("is-minimized")) {
        e.stopPropagation();
        toggleMinimizedBox(targetId);
        return;
      }
      const header = e.target.closest(MIN_HEADER_SEL);
      if (header && header.closest("[data-min-id]") === box) {
        e.stopPropagation();
        toggleMinimizedBox(targetId);
      }
    });

    // Orbit ? Guide modal + first-visit tip chip + Fleet ? Guide buttons
    let guideSeen = false;
    try {
      guideSeen = window.localStorage.getItem(ORBIT_GUIDE_SEEN_KEY) === "1";
    } catch (_) {}
    if (guideSeen && $("orbGuideTipChip")) {
      $("orbGuideTipChip").classList.add("is-hidden");
    }

    if ($("orb-btn-guide")) {
      $("orb-btn-guide").addEventListener("click", () => openOrbitGuideModal("controls"));
    }
    if ($("orbGuideTipOpenBtn")) {
      $("orbGuideTipOpenBtn").addEventListener("click", () => openOrbitGuideModal("controls"));
    }
    document.querySelectorAll("[data-orb-guide-jump]").forEach((tabBtn) => {
      tabBtn.addEventListener("click", () => {
        scrollOrbitGuideTo(tabBtn.getAttribute("data-orb-guide-jump"));
      });
    });
    if ($("orbGuideTipDismiss")) {
      $("orbGuideTipDismiss").addEventListener("click", markOrbitGuideSeen);
    }
    if ($("closeOrbGuideBtn")) {
      $("closeOrbGuideBtn").addEventListener("click", closeOrbitGuideModal);
    }
    if ($("orbGuideBackdrop")) {
      $("orbGuideBackdrop").addEventListener("click", (e) => {
        if (e.target === $("orbGuideBackdrop")) closeOrbitGuideModal();
      });
    }
    document.addEventListener("keydown", (e) => {
      if (dismissOnEscape(e, $("orbGuideBackdrop"))) {
        closeOrbitGuideModal();
      }
    });

    // Keep Live Telemetry Feed minimized 1-line summary in sync with selected focus filter
    const liveFeedCard = $("orbLiveFeedCard");
    if (liveFeedCard) {
      liveFeedCard.addEventListener("click", (e) => {
        const pill = e.target.closest(".orb-scenario-pill");
        if (!pill || !$("orbLiveFeedSummary")) return;
        const spans = pill.querySelectorAll("span");
        const label = spans.length ? spans[spans.length - 1].textContent.trim() : pill.textContent.trim();
        $("orbLiveFeedSummary").textContent = label || "All Live";
      });
    }
  }


  /* ══════════════════════════════════════════════════════════
     PERSONAL LIVE TELEMETRY ADAPTER (100% /v1/live, ZERO FAKE DATA)
     ══════════════════════════════════════════════════════════ */
  const POLL_INTERACTION_GRACE_MS = 2500;
  const POLL_TOGGLE_RESTORE_SUPPRESS_MS = 80;
  const POLL_INTERACTIVE_SELECTOR = 'button, a, input, select, textarea, summary, [role="button"], [role="tab"]';
  const POLL_SCROLL_SELECTORS = ["#orchStream", ".app-main", "#chatsThreadList"];
  if (typeof window.__fwLivePollEpoch !== "number") window.__fwLivePollEpoch = 0;
  if (typeof window.__fwLastUserInteractionMs !== "number") window.__fwLastUserInteractionMs = 0;
  window.__fwPollInteractionGraceMs = POLL_INTERACTION_GRACE_MS;

  if (!window.__fwLivePollEpochBound) {
    window.__fwLivePollEpochBound = true;
    const onPollUserInteraction = (ev) => {
      const t = ev && ev.target;
      if (!t || t.nodeType !== 1) return;
      if (ev.type === "toggle") {
        if (window.__fwRestoringPollUiState || Date.now() < (window.__fwSuppressToggleUntilMs || 0)) return;
        if (t.tagName !== "DETAILS" && !(t.closest && t.closest(POLL_INTERACTIVE_SELECTOR))) return;
      } else if (!(t.closest && t.closest(POLL_INTERACTIVE_SELECTOR))) {
        return;
      }
      window.__fwLivePollEpoch += 1;
      window.__fwLastUserInteractionMs = Date.now();
    };
    ["pointerdown", "change", "input", "submit", "toggle"].forEach((evtName) => {
      document.addEventListener(evtName, onPollUserInteraction, true);
    });
  }

  function isPollResponseStale(reqEpoch, force) {
    if (force) return false;
    return reqEpoch !== window.__fwLivePollEpoch
      || (Date.now() - window.__fwLastUserInteractionMs) < POLL_INTERACTION_GRACE_MS;
  }

  function shouldSkipBackgroundHydrate() {
    if (document.hidden) return true;
    if (document.querySelector("dialog[open]")) return true;
    const ae = document.activeElement;
    if (!ae || !ae.tagName) return false;
    const tag = ae.tagName.toUpperCase();
    if (tag !== "INPUT" && tag !== "TEXTAREA" && tag !== "SELECT") return false;
    if (ae.closest("#settingsBackdrop.is-open")) return true;
    const activePanel = document.querySelector(".tab-panel.is-active");
    return Boolean(!activePanel || activePanel.contains(ae));
  }

  function capturePollUiState() {
    const detailsOpen = new Map();
    document.querySelectorAll("details[id], details[data-min-id]").forEach((el) => {
      const key = el.id ? ("id:" + el.id) : ("min:" + (el.getAttribute("data-min-id") || ""));
      if (key !== "min:") detailsOpen.set(key, Boolean(el.open));
    });
    const scrolls = [];
    POLL_SCROLL_SELECTORS.forEach((sel) => {
      const el = document.querySelector(sel);
      if (el) scrolls.push({ sel, top: el.scrollTop });
    });
    return { detailsOpen, scrolls };
  }

  function restorePollUiState(snap) {
    if (!snap) return;
    window.__fwRestoringPollUiState = true;
    window.__fwSuppressToggleUntilMs = Date.now() + POLL_TOGGLE_RESTORE_SUPPRESS_MS;
    try {
      if (snap.detailsOpen && snap.detailsOpen.size > 0) {
        document.querySelectorAll("details[id], details[data-min-id]").forEach((el) => {
          const key = el.id ? ("id:" + el.id) : ("min:" + (el.getAttribute("data-min-id") || ""));
          if (snap.detailsOpen.has(key)) {
            const wantOpen = snap.detailsOpen.get(key);
            if (Boolean(el.open) !== wantOpen) {
              el.open = wantOpen;
            }
          }
        });
      }
      if (Array.isArray(snap.scrolls)) {
        snap.scrolls.forEach((entry) => {
          const el = document.querySelector(entry.sel);
          if (el && el.scrollTop !== entry.top) {
            el.scrollTop = entry.top;
          }
        });
      }
    } finally {
      window.__fwRestoringPollUiState = false;
    }
  }

  window.__fwCapturePollUiState = capturePollUiState;
  window.__fwRestorePollUiState = restorePollUiState;

  const LIVE_POLL_VISIBLE_MS = 5000;
  const LIVE_POLL_SLOW_VISIBLE_MS = 15000;
  const LIVE_POLL_INFLIGHT_PROMPT_MS = 15000;
  const LIVE_POLL_ERROR_BASE_MS = 6000;
  const LIVE_POLL_ERROR_MAX_MS = 30000;
  const LIVE_POLL_ERROR_BACKOFF_EXP_CAP = 3;
  const LIVE_FETCH_SLOW_THRESHOLD_MS = 2500;
  const LIVE_OFFLINE_FAILURE_THRESHOLD = 2;
  const LIVE_SLOW_DOWNLINK_MBPS = 2;
  const LIVE_POLL_MS = LIVE_POLL_VISIBLE_MS;
  const LIVE_HEADER_TICK_MS = 1000;
  const LIVE_STALE_MS = 20000;
  let quotaOnHold = true;
  const IDLE_POLL_MS = 60000;
  const TAILSCALE_STATUS_POLL_MS = 15000;
  const REGRESSION_SUMMARY_POLL_MS = 15000;
  const REGRESSION_RECEIPT_DISPLAY_CAP = 5;
  const REGRESSION_HEAD_SHORT_LEN = 7;
  const LIVE_AUX_FETCH_TIMEOUT_MS = 5000;
  const HTTP_STATUS_UNAUTHORIZED = 401;
  let livePollTimerId = 0;
  let liveTailscaleTimerId = 0;
  let liveRegressionTimerId = 0;
  let liveHeaderTickTimerId = 0;
  let liveTailscaleStatus = null;
  let liveTailscaleInFlight = false;
  let liveRegressionSummary = null;
  let liveRegressionInFlight = false;
  try {
    Object.keys(window.localStorage || {}).forEach((k) => { if (/sim.?traffic/i.test(k)) window.localStorage.removeItem(k); });
  } catch (_) {}
  const LIVE_SNAPSHOT_CACHE_KEY = "fw_live_snapshot_cache_v1";
  let liveData = null;
  // Only a successful /v1/live read advances snapshot age or resets the failure count.
  let liveLastOkMs = 0;
  let liveInFlight = false;
  let liveFetchErr = null;
  let liveUsingCachedSnapshot = false;
  let liveConsecutiveErrors = 0;
  let liveLastDurationMs = 0;

  function isSlowNetworkConnection() {
    if (liveLastDurationMs >= LIVE_FETCH_SLOW_THRESHOLD_MS) return true;
    const conn = (typeof navigator !== "undefined" && (navigator.connection || navigator.mozConnection || navigator.webkitConnection)) || null;
    if (!conn) return false;
    if (conn.saveData === true) return true;
    const eff = String(conn.effectiveType || "").toLowerCase();
    if (eff === "slow-2g" || eff === "2g" || eff === "3g") return true;
    if (String(conn.type || "").toLowerCase() === "cellular" && typeof conn.downlink === "number" && conn.downlink > 0 && conn.downlink < LIVE_SLOW_DOWNLINK_MBPS) {
      return true;
    }
    return false;
  }
  window.__fwIsSlowConnection = isSlowNetworkConnection;
  // Status heartbeats describe reachability, independent of the last telemetry snapshot.
  window.__fwMarkLiveHeartbeat = () => { window.__fwMarkLiveHeartbeat.at = Date.now(); };
  let liveCachedSavedAtMs = 0;
  let liveLiveSyncedOnce = false;

  function formatCachedAgeLabel(savedMs) {
    if (!savedMs || !Number.isFinite(savedMs)) return "Cached snapshot";
    const diffS = Math.max(0, Math.round((Date.now() - savedMs) / 1000));
    if (diffS < 60) return "Cached " + diffS + "s ago";
    if (diffS < 3600) return "Cached " + Math.floor(diffS / 60) + "m ago";
    if (diffS < 86400) return "Cached " + Math.floor(diffS / 3600) + "h ago";
    return "Cached " + Math.floor(diffS / 86400) + "d ago";
  }

  function loadLiveSnapshotCache() {
    if (fwDemoActive()) return null;
    try {
      const raw = window.localStorage.getItem(LIVE_SNAPSHOT_CACHE_KEY);
      if (!raw) return null;
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== "object" || !parsed.data || typeof parsed.data !== "object") return null;
      if (fwSyntheticSnapshot(parsed.data)) return null;
      const savedMs = Number(parsed.saved_at_ms || 0);
      if (!savedMs || !Number.isFinite(savedMs)) return null;
      return {
        saved_at_ms: savedMs,
        data: parsed.data,
        tailscale_status: (parsed.tailscale_status && typeof parsed.tailscale_status === "object") ? parsed.tailscale_status : null
      };
    } catch (_) {
      return null;
    }
  }

  function saveLiveSnapshotCache(data, tsStatus) {
    if (fwDemoActive() || fwSyntheticSnapshot(data)) return;
    if (!data || typeof data !== "object") return;
    const prev = loadLiveSnapshotCache();
    const payload = {
      saved_at_ms: Date.now(),
      data: data,
      tailscale_status: tsStatus || (prev && prev.tailscale_status) || null
    };
    try {
      window.localStorage.setItem(LIVE_SNAPSHOT_CACHE_KEY, JSON.stringify(payload));
    } catch (_) {
      try {
        const slim = Object.assign({}, data);
        if (Array.isArray(slim.audit_log) && slim.audit_log.length > 20) slim.audit_log = slim.audit_log.slice(-20);
        if (Array.isArray(slim.active_prompts) && slim.active_prompts.length > 20) slim.active_prompts = slim.active_prompts.slice(-20);
        payload.data = slim;
        window.localStorage.setItem(LIVE_SNAPSHOT_CACHE_KEY, JSON.stringify(payload));
      } catch (_e2) {}
    }
  }

  function updateTailscaleReconnectPill() {
    const pill = $("fwTailscaleReconnectPill");
    if (!pill) return;
    const showPill = Boolean(liveUsingCachedSnapshot || liveFetchErr) && !window.fwPairing?.needsLogin?.();
    if (pill.hidden === showPill) pill.hidden = !showPill;
    if (!showPill) return;
    const textEl = $("fwTailscaleReconnectText");
    const ageEl = $("fwTailscaleReconnectAge");
    const refMs = liveLastOkMs || liveCachedSavedAtMs;
    if (textEl) {
      textEl.textContent = window.fwRemoteAccess?.pillText?.() || "Reconnecting to Tailscale…";
    }
    if (ageEl) {
      ageEl.textContent = refMs ? formatCachedAgeLabel(refMs) : "Retrying";
    }
  }
  // All Colab settings writers share a deadline, including the response body.
  window.fwColabSettings = {
    path: "/v1/colab/settings",
    pending: null, signal: null, revision: 0,
    async run(send, submitted) {
      if (this.pending) throw new Error("A Colab settings save is already in progress.");
      window.__fwRefreshColabStatus?.invalidate?.();
      let refresh = false;
      const pending = fwTimedRequest(window.__fwColabFetchTimeoutMs || 15000, async signal => {
        this.signal = signal;
        const res = await send(signal);
        const data = await res.json().catch(() => null);
        return { res, data };
      });
      this.pending = pending;
      try {
        const result = await pending;
        if (result.res.ok && result.data && !result.data.error) {
          // A standalone catalog save can lose its follow-up GET to the next writer.
          // Publish the confirmed toggle before releasing the lock.
          if (typeof submitted?.always_active === "boolean" && result.data.always_active === submitted.always_active) {
            window.__fwColabRuntime = { ...window.__fwColabRuntime, always_active: submitted.always_active };
            this.redraw?.();
          }
          this.revision++;
        }
        return result;
      } catch (error) {
        refresh = true;
        throw error;
      } finally {
        this.pending = this.signal = null;
        if (refresh) void window.__fwRefreshColabStatus?.(true);
      }
    },
    patch(patch) {
      return this.run(signal => fetch(this.path, {
        method: "PATCH", credentials: "same-origin", signal,
        headers: { "Content-Type": "application/json" }, body: JSON.stringify(patch)
      }), patch);
    }
  };

  let swimlaneZoom = 1.0;
  let swimlaneGroupMode = "project";
  let pinchStartDist = 0;
  let pinchStartZoom = 1.0;
  const hooksToggleInFlight = {};

  function normalizeSwimlaneGroupMode(val) {
    return val === "provider" ? "provider" : "project";
  }

