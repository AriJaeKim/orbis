  function readOnboardingCache() {
    try {
      const raw = window.localStorage.getItem(ONBOARDING_STORAGE_KEY);
      if (!raw) return null;
      const parsed = JSON.parse(raw);
      return (parsed && typeof parsed === "object") ? parsed : { completed: true, mode: "simple" };
    } catch (_) {
      return null;
    }
  }

  function writeOnboardingCache(payload) {
    try {
      window.localStorage.setItem(ONBOARDING_STORAGE_KEY, JSON.stringify(payload));
    } catch (_) {
      // Ignore storage errors in sandboxed/private contexts
    }
  }

  function detectCurrentVibeProvider() {
    const prov = $("composerFamily") ? $("composerFamily").value : "Auto";
    if (prov === "Claude") return "Claude";
    if (prov === "Codex" || prov === "Codex API Key") return "Codex";
    if (prov === "Antigravity") return "Gemini";
    if (prov === "Bonsai (Local)") return "Local Bonsai";
    return "Auto";
  }

  function syncOnboardingDraftFromState(preferredMode) {
    onboardingDraft.step = 1;
    onboardingDraft.mode = normalizePrefMode(preferredMode) || normalizePrefMode(state.mode) || "default";
    onboardingDraft.vibeAutoApprove = state.simpleTempo === "fast";
    onboardingDraft.vibeClarify = !!state.askClarifyByMode.vibe;
    onboardingDraft.vibeProvider = detectCurrentVibeProvider();
    onboardingDraft.proStreams = String(state.delegation.maxStreams || "4");
    onboardingDraft.proAgents = normalizeAgentCount(state.delegation.agentCount);
    onboardingDraft.proHooks = !!state.hooksEnabled;
    onboardingDraft.proEnc = ENCRYPTION_META[state.encryptionMode] ? state.encryptionMode : "keychain";
    onboardingDraft.proEnv = cloneProEnv(state.proEnv);
    onboardingDraft.proProviders = {};
    state.providers.forEach((p) => {
      onboardingDraft.proProviders[p.id] = p.enabledOnOverview !== false;
    });
  }

  const ONBOARD_V13_STORAGE_KEY = "fw_live_onboarded_v13";
  const ONBOARD_SAMPLE_PROMPT = "Check my connected devices, summarize pending reviews, and inspect live quota headroom.";

  function markOnboardedV13() {
    try {
      window.localStorage.setItem(ONBOARD_V13_STORAGE_KEY, "1");
    } catch (_) {}
  }

  function renderOnboardingModal() {
    const stepPill = $("onboardingStepPill");
    const titleEl = $("onboardingTitle");
    const subEl = $("onboardingSub");
    const step1 = $("onboardingStep1");
    const step2 = $("onboardingStep2");
    const step3 = $("onboardingStep3");
    const backBtn = $("onboardingBackBtn");
    const finishOnlyBtn = $("onboardingFinishOnlyBtn");
    const primaryBtn = $("onboardingPrimaryBtn");

    if (!step1 || !step2 || !step3) return;

    const step = onboardingDraft.step === 2 ? 2 : (onboardingDraft.step === 3 ? 3 : 1);
    onboardingDraft.step = step;
    step1.classList.toggle("is-active", step === 1);
    step2.classList.toggle("is-active", step === 2);
    step3.classList.toggle("is-active", step === 3);

    if (step === 1) {
      if (stepPill) stepPill.textContent = "Step 1 of 3";
      if (titleEl) titleEl.textContent = "Pick how you work";
      if (subEl) subEl.textContent = "Choose a calm starting view. You can switch modes anytime from the top bar.";
      if (backBtn) backBtn.style.display = "none";
      if (finishOnlyBtn) finishOnlyBtn.style.display = "none";
      if (primaryBtn) primaryBtn.textContent = "Continue →";
    } else if (step === 2) {
      if (stepPill) stepPill.textContent = "Step 2 of 3";
      if (titleEl) titleEl.textContent = "Multi-device, agents & reviews in one place";
      if (subEl) subEl.textContent = "Watch your PCs, active AI sessions, pending reviews, and live quota in one calm view.";
      if (backBtn) backBtn.style.display = "inline-flex";
      if (finishOnlyBtn) finishOnlyBtn.style.display = "none";
      if (primaryBtn) primaryBtn.textContent = "Next: Safe Console Check →";
    } else {
      if (stepPill) stepPill.textContent = "Step 3 of 3";
      if (titleEl) titleEl.textContent = "Try a safe live console check";
      if (subEl) subEl.textContent = "Run a 1-tap read-only preview check to watch the Live Execution Console stream telemetry — zero mutations.";
      if (backBtn) backBtn.style.display = "inline-flex";
      if (finishOnlyBtn) finishOnlyBtn.style.display = "inline-flex";
      if (primaryBtn) primaryBtn.textContent = "Run Safe Console Check";
    }

    document.querySelectorAll("[data-ob-mode]").forEach((card) => {
      const m = card.getAttribute("data-ob-mode");
      const active = m === onboardingDraft.mode;
      card.classList.toggle("is-selected", active);
      card.setAttribute("aria-checked", String(active));
    });
  }

  function openOnboardingModal(preferredMode) {
    closeHeaderModeMenu();
    const styleLoad = window.fwLoadStyle?.("fwTourStyle")?.catch?.(() => {});
    const scriptLoad = window.fwTour ? null : window.fwLoadScript?.("fwTourScript");
    const loading = scriptLoad ? Promise.all([styleLoad, scriptLoad]) : null;
    // Without the tour script, the older modal still opens.
    if (loading) loading.catch(() => {}).then(() => showOnboarding(preferredMode));
    else showOnboarding(preferredMode);
  }

  function showOnboarding(preferredMode) {
    if (window.fwTour && window.fwTour.enabled()) { window.fwTour.open(preferredMode); return; }
    syncOnboardingDraftFromState(preferredMode);
    renderOnboardingModal();
    const bd = $("onboardingBackdrop");
    if (bd) {
      openExclusiveDrawer(bd, closeOnboardingModal);
      if ($("onboardingPrimaryBtn")) $("onboardingPrimaryBtn").focus();
    }
  }

  function closeOnboardingModal() {
    const bd = $("onboardingBackdrop");
    if (bd) bd.classList.remove("is-open");
  }

  function skipOnboarding() {
    markOnboardedV13();
    const targetMode = normalizePrefMode(onboardingDraft.mode) || normalizePrefMode(state.mode) || "default";
    applyMode(targetMode, { skipOnboardingSync: true });
    writeOnboardingCache({
      completed: true,
      skipped: true,
      mode: targetMode,
      updatedAt: Date.now()
    });
    closeOnboardingModal();
    showToast("Skipped tour — " + (MODE_LABELS[targetMode] || "Default") + " mode active");
  }

  function finishOnboardingV13(runSamplePrompt) {
    markOnboardedV13();
    const targetMode = normalizePrefMode(onboardingDraft.mode) || "default";
    applyMode(targetMode, { skipOnboardingSync: true });
    writeOnboardingCache({
      completed: true,
      skipped: false,
      mode: targetMode,
      updatedAt: Date.now()
    });
    closeOnboardingModal();
    if (runSamplePrompt) {
      switchTab("overview");
      const ta = $("composerTextarea");
      if (ta) {
        ta.value = ONBOARD_SAMPLE_PROMPT;
        updateGoalClarity();
      }
      submitComposer();
      const consolePanel = $("promptConsolePanel");
      if (consolePanel) {
        consolePanel.classList.remove("is-hidden");
        consolePanel.classList.remove("is-minimized");
      }
    } else {
      showToast("Welcome to Fleet Watch — " + (MODE_LABELS[targetMode] || "Default") + " mode ready");
    }
  }

  window.fwTourBridge = Object.freeze({
    modeLabels: Object.freeze(Object.assign({}, MODE_LABELS)),
    samplePrompt: ONBOARD_SAMPLE_PROMPT,
    getMode: () => normalizePrefMode(state.mode) || "default",
    applyMode: (mode) => {
      const m = normalizePrefMode(mode) || "default";
      applyMode(m, { skipOnboardingSync: true });
      return m;
    },
    finish: (mode, skipped) => {
      const m = normalizePrefMode(mode) || "default";
      markOnboardedV13();
      applyMode(m, { skipOnboardingSync: true });
      writeOnboardingCache({ completed: true, skipped: !!skipped, mode: m, updatedAt: Date.now() });
      closeOnboardingModal();
      return m;
    },
    runSafeCheck: (prompt) => {
      switchTab("overview");
      const ta = $("composerTextarea");
      if (!ta) return Promise.resolve({ ok: false, error: "composer_missing" });
      ta.value = String(prompt || ONBOARD_SAMPLE_PROMPT);
      updateGoalClarity();
      const cp = $("promptConsolePanel");
      if (cp) { cp.classList.remove("is-hidden"); cp.classList.remove("is-minimized"); }
      return submitComposer();
    },
    toast: (msg) => showToast(String(msg))
  });

