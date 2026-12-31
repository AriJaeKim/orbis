  function init() {
    prefsHydrating = true;
    loadCustomization();
    loadPass3State();
    hydrateDelegationFromDaemon();
    loadProEnv();
    loadInbox();
    loadMaximizeUsage();

    const savedPrefs = readLivePrefs();
    const cachedOnboarding = readOnboardingCache();
    const savedMode =
      normalizePrefMode(savedPrefs && savedPrefs.mode) ||
      normalizePrefMode(cachedOnboarding && cachedOnboarding.mode) ||
      "default";
    state.mode = savedMode;
    if (document.documentElement.getAttribute("data-mode") !== savedMode) {
      document.documentElement.setAttribute("data-mode", savedMode);
    }
    const savedTheme = normalizePrefTheme(savedPrefs && savedPrefs.theme) || "dark";
    const savedThemeId = normalizePrefThemeId(savedPrefs && savedPrefs.themeId) || (savedTheme === "light" ? "alabaster" : (savedTheme === "high-contrast" ? "high-contrast" : "obsidian"));
    const savedCustomTheme = (savedPrefs && savedPrefs.customTheme && typeof savedPrefs.customTheme === "object") ? savedPrefs.customTheme : null;
    const savedBgStyle = normalizeBgStyle(savedPrefs && savedPrefs.backgroundStyle);
    const savedBgBlurPx = (savedPrefs && typeof savedPrefs.bgBlurPx === "number" && !isNaN(savedPrefs.bgBlurPx)) ? fwClamp(savedPrefs.bgBlurPx, 0, 20) : 6;
    const savedBgDimPct = (savedPrefs && typeof savedPrefs.bgDimPct === "number" && !isNaN(savedPrefs.bgDimPct)) ? fwClamp(savedPrefs.bgDimPct, 0, 85) : 45;
    const savedOrbit = normalizePrefOrbit(savedPrefs && savedPrefs.orbit) || "3d";
    state.theme = savedTheme;
    state.themeId = savedThemeId;
    state.customTheme = savedCustomTheme;
    state.backgroundStyle = savedBgStyle;
    state.bgBlurPx = savedBgBlurPx;
    state.bgDimPct = savedBgDimPct;
    state.companionEnabled = !!(savedPrefs && savedPrefs.companionEnabled === true);
    state.companionAvatar = normalizeCompanionAvatar(savedPrefs && savedPrefs.companionAvatar);
    state.companionName = (savedPrefs && typeof savedPrefs.companionName === "string" && savedPrefs.companionName.trim()) ? savedPrefs.companionName.trim().slice(0, 24) : "Mika";
    state.companionPersona = (savedPrefs && typeof savedPrefs.companionPersona === "string" && savedPrefs.companionPersona.trim()) ? savedPrefs.companionPersona.trim().slice(0,
      80) : "Calm co-pilot · cheers wins, flags quota holds";
    state.orbitView = savedOrbit;
    state.flashy = (savedOrbit === "flashy");
    state.showOrbitThreads = !!(savedPrefs && savedPrefs.showOrbitThreads === true);
    state.muteOfflineOrbit = !!(savedPrefs && savedPrefs.muteOfflineOrbit === true);
    state.showOrbitLegend = !!(savedPrefs && savedPrefs.showOrbitLegend === true);
    state.orbitRingOrder = normalizeOrbitRingOrder(savedPrefs && savedPrefs.orbitRingOrder);
    state.orbitDensityManual = !!(savedPrefs && savedPrefs.orbitDensityManual === true);
    state.orbitDensity = (savedPrefs && savedPrefs.orbitDensity === "detailed") ? "detailed" : "calm";

    state.enabledProviders = createDefaultEnabledProviders();
    if (savedPrefs && savedPrefs.enabledProviders && typeof savedPrefs.enabledProviders === "object") {
      BUILTIN_COMPOSER_PROVIDERS.forEach((p) => {
        if (typeof savedPrefs.enabledProviders[p] === "boolean") {
          state.enabledProviders[p] = savedPrefs.enabledProviders[p];
        }
      });
    }
    state.customProviders = [];
    if (savedPrefs && Array.isArray(savedPrefs.customProviders)) {
      const seenCustom = Object.create(null);
      savedPrefs.customProviders.slice(0, 12).forEach((cp) => {
        if (!cp || typeof cp !== "object") return;
        const name = sanitizePlainProviderText(cp.name, 40);
        if (!name) return;
        const low = name.toLowerCase();
        if (low === "auto" || seenCustom[low] || BUILTIN_COMPOSER_PROVIDERS.some((b) => b.toLowerCase() === low)) return;
        seenCustom[low] = true;
        state.customProviders.push({
          name,
          models: sanitizeCustomModelsInput(cp.models)
        });
      });
    }

    if (savedPrefs && savedPrefs.blocks && typeof savedPrefs.blocks === "object") {
      OVERVIEW_BLOCK_DEFS.forEach((def) => {
        if (typeof savedPrefs.blocks[def.key] === "boolean") {
          state.overviewBlocks[def.key] = savedPrefs.blocks[def.key];
        }
      });
    }
    if (savedPrefs && savedPrefs.maxToken && typeof savedPrefs.maxToken === "object") {
      if (typeof savedPrefs.maxToken.en === "boolean") {
        state.maximizeUsage.enabled = savedPrefs.maxToken.en;
      }
      if (savedPrefs.maxToken.m && typeof savedPrefs.maxToken.m === "object") {
        MAX_USAGE_LEVERS.forEach((lv) => {
          if (typeof savedPrefs.maxToken.m[lv.key] === "boolean") {
            state.maximizeUsage.modules[lv.key] = savedPrefs.maxToken.m[lv.key];
          }
        });
      }
    }
    if (savedPrefs && typeof savedPrefs.zoom === "number" && !isNaN(savedPrefs.zoom)) {
      swimlaneZoom = Math.max(1.0, Math.min(2.6, Math.round(savedPrefs.zoom * 100) / 100));
    }
    swimlaneGroupMode = normalizeSwimlaneGroupMode(savedPrefs && savedPrefs.swimlaneMode);
    syncSwimlaneGroupToggleUi();

    syncPrioritizationAgentsFromDelegation();
    orbitEngine = createOrbitVisualizerEngine();
    window.__fwOrbit = orbitEngine;
    if (window.fwFleetInfraToggles) window.fwFleetInfraToggles.syncOrbis();
    mountComposer();
    const savedComputer = normalizeComposerComputer(savedPrefs && (savedPrefs.computer || (savedPrefs.composer && savedPrefs.composer.computer)));
    const savedProvider = normalizeComposerProvider(savedPrefs && (savedPrefs.provider || (savedPrefs.composer && savedPrefs.composer.provider)));
    const savedModel = (savedPrefs && (savedPrefs.model || (savedPrefs.composer && savedPrefs.composer.model))) || "Auto";
    const savedEffort = normalizeComposerEffort(savedPrefs && (savedPrefs.effort || (savedPrefs.composer && savedPrefs.composer.effort)));
    window.__fwExplicitComposerTarget = Boolean(
      savedPrefs && (savedPrefs.explicitTarget || (savedProvider && savedProvider !== "Auto"))
    );
    setComposerComputer(savedComputer, { skipSave: true });
    syncComposerModelCascade(savedProvider, savedModel, savedEffort, { skipSave: true });
    renderProvidersModelsSettings();
    applyShowOrbitThreads(state.showOrbitThreads, { skipSave: true });
    applyMuteOfflineOrbit(state.muteOfflineOrbit, { skipSave: true });
    applyShowOrbitLegend(state.showOrbitLegend, { skipSave: true });
    applyOrbitLiveFeedOpen(false);
    applyOrbitRingOrder(state.orbitRingOrder, { skipSave: true });
    applyOverviewBlockVisibility();
    renderClarifyControl();
    renderDelegation();
    renderHooksControl();
    renderProEnvSettings();
    renderCoreConnect();
    renderMaximizeUsage();
    void hydrateLiveMaximizeUsage();
    renderOverviewStatus();
    renderQuotas();
    renderPipeline();
    renderSafety();
    renderFleet();
    renderInbox();
    renderPrioritizationPanel();
    updateOrbitLauncherSummary();
    renderUnderTheHoodCard();
    updateGoalClarity();
    renderCustomizeModal();
    wireEvents();
    window.fwWhenShown("settingsLicenseTag", refreshLicenseTag);
    wireLiveExtras();
    initPass8Ui();
    initPass13Ux();

    // Personal Live: restore all saved user preferences cleanly without onboarding modal
    renderCompanionAvatarPreviews();
    applyTheme(savedThemeId, { customTheme: savedCustomTheme, skipUndo: true, skipSave: true });
    applyBackgroundSettings({ skipSave: true });
    renderCompanionWidget();
    applyMode(savedMode, { skipOnboardingSync: true, initialHydrate: true });
    if (state.orbitDensityManual) {
      applyOrbitDensity(state.orbitDensity, { manual: true, skipSave: true });
    } else {
      const defDensity = (savedMode === "engineer" || savedMode === "complex") ? "detailed" : "calm";
      applyOrbitDensity(defDensity, { manual: false, skipSave: true });
    }
    if (orbitEngine) {
      orbitEngine.setMode(savedOrbit);
    }
    applySwimlaneZoom(swimlaneZoom);
    if (savedPrefs && typeof savedPrefs.fleetSub === "string" && savedPrefs.fleetSub) {
      switchFleetSub(savedPrefs.fleetSub);
    }
    const savedTab = normalizePrefTab(savedPrefs && savedPrefs.tab) || "overview";
    switchTab(savedTab);

    prefsHydrating = false;
    if (savedPrefs && !fwDemoActive()) {
      saveLivePrefs();
    }

    // Resolve connection setup first so the product tour never covers Login.
    window.fwStartFirstTour = () => {
      try {
        if (window.localStorage.getItem(ONBOARD_V13_STORAGE_KEY) !== "1") openOnboardingModal(savedMode);
      } catch (_) {}
    };

    wireOrchestratorPage();

    // Immediate live hydration from cached snapshot + adaptive visible/hidden polling + 1s freshness tick
    const reconnectPillBtn = $("fwTailscaleReconnectPill");
    if (reconnectPillBtn && !reconnectPillBtn.__fwWired) {
      reconnectPillBtn.__fwWired = true;
      reconnectPillBtn.addEventListener("click", () => {
        fetchLive(true);
        fetchLiveTailscaleStatus();
      });
    }
    const cachedSnap = loadLiveSnapshotCache();
    if (cachedSnap) {
      liveUsingCachedSnapshot = true;
      liveCachedSavedAtMs = cachedSnap.saved_at_ms;
      if (cachedSnap.tailscale_status) {
        liveTailscaleStatus = cachedSnap.tailscale_status;
        renderLiveTailscaleStatus(cachedSnap.tailscale_status);
      }
      hydrateFromLive(cachedSnap.data, { force: true, fromCache: true });
      updateLiveHeaderStatus();
    }

    function scheduleNextLivePoll() {
      if (livePollTimerId) {
        window.clearTimeout(livePollTimerId);
        livePollTimerId = 0;
      }
      if (document.hidden) return;
      let nextDelayMs = LIVE_POLL_VISIBLE_MS;
      if (liveConsecutiveErrors > 0) {
        const exp = Math.min(liveConsecutiveErrors - 1, LIVE_POLL_ERROR_BACKOFF_EXP_CAP);
        nextDelayMs = Math.min(LIVE_POLL_ERROR_MAX_MS, LIVE_POLL_ERROR_BASE_MS * Math.pow(2, exp));
      } else if (typeof window.__fwOrchIsRunning === "function" && window.__fwOrchIsRunning()) {
        nextDelayMs = Math.max(nextDelayMs, LIVE_POLL_INFLIGHT_PROMPT_MS);
      } else if (isSlowNetworkConnection()) {
        nextDelayMs = Math.max(nextDelayMs, LIVE_POLL_SLOW_VISIBLE_MS);
      }
      // Stays under the 20 s "LIVE · STALE" badge threshold.
      if (globalThis.fwBusy?.() === false) nextDelayMs = Math.max(nextDelayMs, LIVE_POLL_SLOW_VISIBLE_MS);
      livePollTimerId = window.setTimeout(async () => {
        livePollTimerId = 0;
        if (document.hidden) return;
        try {
          await fetchLive(false);
        } finally {
          scheduleNextLivePoll();
        }
      }, nextDelayMs);
    }

    window.addEventListener("online", () => {
      if (!document.hidden) {
        fetchLive(false).finally(() => scheduleNextLivePoll());
        fetchLiveTailscaleStatus();
      }
    });

    initLocalLlmControls();
    if (!document.hidden) {
      fetchLive(false).finally(() => scheduleNextLivePoll());
      fetchLiveTailscaleStatus();
      fetchLiveRegressionSummary();
      refreshOrchLiveStatus?.("boot");
    }

    if (liveTailscaleTimerId) fwStopInterval(liveTailscaleTimerId);
    liveTailscaleTimerId = fwVisibleInterval(() => {
      if (!document.hidden) fetchLiveTailscaleStatus();
    }, TAILSCALE_STATUS_POLL_MS, IDLE_POLL_MS);

    if (liveRegressionTimerId) fwStopInterval(liveRegressionTimerId);
    liveRegressionTimerId = fwVisibleInterval(() => {
      if (!document.hidden) fetchLiveRegressionSummary();
    }, REGRESSION_SUMMARY_POLL_MS, IDLE_POLL_MS * 2);

    if (liveHeaderTickTimerId) fwStopInterval(liveHeaderTickTimerId);
    liveHeaderTickTimerId = fwVisibleInterval(() => {
      if (!document.hidden) updateLiveHeaderStatus();
    }, LIVE_HEADER_TICK_MS);

    const STATUS_ACTIVE_POLL_MS = 10000;
    const STATUS_IDLE_POLL_MS = 60000;
    fwVisibleInterval(() => refreshOrchLiveStatus?.(), STATUS_ACTIVE_POLL_MS, STATUS_IDLE_POLL_MS);
    fwOnResume(() => fetchLive(false).finally(scheduleNextLivePoll));
    // A user returning from idle should not wait out the slower idle delay.
    document.addEventListener("fw-wake", () => {
      if (!document.hidden) fetchLive(false).finally(scheduleNextLivePoll);
    });
    document.addEventListener("visibilitychange", () => {
      if (document.hidden) {
        scheduleNextLivePoll();
        liveRenderFp.applied = null;
        liveRenderFp.snapshot = null;
      }
    });
  }

  init();
})();
