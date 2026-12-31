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

  function _unusedLegacyOnboardingStub() {
    // Legacy Pass #4 controls preserved as no-op for compatibility
    if ($("obVibeAutoApproveToggle")) {
      $("obVibeAutoApproveToggle").setAttribute("aria-checked", String(!!onboardingDraft.vibeAutoApprove));
    }
    if ($("obVibeClarifyToggle")) {
      $("obVibeClarifyToggle").setAttribute("aria-checked", String(!!onboardingDraft.vibeClarify));
    }
    document.querySelectorAll("[data-ob-vibe-prov]").forEach((chip) => {
      const p = chip.getAttribute("data-ob-vibe-prov");
      const active = p === onboardingDraft.vibeProvider;
      chip.classList.toggle("is-active", active);
      chip.setAttribute("aria-checked", String(active));
    });

    // Step 2b Professional controls
    const streamsStr = String(onboardingDraft.proStreams || "4");
    if ($("obProStreamsTag")) $("obProStreamsTag").textContent = formatStreamsLabel(streamsStr);
    if ($("obProStreamsInput") && document.activeElement !== $("obProStreamsInput")) {
      $("obProStreamsInput").value = streamsStr === "auto" ? "4" : streamsStr;
    }
    document.querySelectorAll("[data-ob-pro-streams]").forEach((btn) => {
      btn.classList.toggle("is-active", btn.getAttribute("data-ob-pro-streams") === streamsStr);
    });

    const agentsVal = normalizeAgentCount(onboardingDraft.proAgents);
    if ($("obProAgentsTag")) {
      $("obProAgentsTag").textContent = formatAgentCountLabel(agentsVal);
    }
    if ($("obProAgentsInput") && document.activeElement !== $("obProAgentsInput")) {
      if (agentsVal === "auto") {
        $("obProAgentsInput").value = "";
        $("obProAgentsInput").placeholder = "Auto";
      } else if (agentsVal === "unlimited") {
        $("obProAgentsInput").value = "";
        $("obProAgentsInput").placeholder = "∞";
      } else {
        $("obProAgentsInput").value = String(agentsVal);
        $("obProAgentsInput").placeholder = "Auto";
      }
    }
    document.querySelectorAll("[data-ob-pro-agents]").forEach((btn) => {
      const v = btn.getAttribute("data-ob-pro-agents");
      const active = (v === "auto" && agentsVal === "auto")
        || (v === "unlimited" && agentsVal === "unlimited")
        || (typeof agentsVal === "number" && Number(v) === agentsVal);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    const draftEnv = onboardingDraft.proEnv || createDefaultProEnv();
    const draftHookCount = countActiveProHooks(draftEnv.hooks);
    const draftFleetCount = countActiveComputeFleet(draftEnv.computeFleet);

    if ($("obProHooksToggle")) {
      $("obProHooksToggle").setAttribute("aria-checked", String(!!onboardingDraft.proHooks));
    }
    if ($("obProHooksBadge")) {
      $("obProHooksBadge").textContent = onboardingDraft.proHooks ? (draftHookCount + "/5 local selections") : "Local preferences off";
      $("obProHooksBadge").className = "tag mono " + (onboardingDraft.proHooks && draftHookCount > 0 ? "ok" : "amber");
    }
    if ($("obProGranularHooksList")) {
      $("obProGranularHooksList").innerHTML = buildGranularHooksHtml(draftEnv.hooks, !!onboardingDraft.proHooks, "data-ob-env-hook");
    }

    if ($("obProComputeTag")) {
      $("obProComputeTag").textContent = draftFleetCount + "/5 active";
      $("obProComputeTag").className = "tag mono " + (draftFleetCount > 0 ? "ok" : "amber");
    }
    if ($("obProComputeFleetGrid")) {
      $("obProComputeFleetGrid").innerHTML = buildComputeFleetHtml(draftEnv.computeFleet, "data-ob-env-compute");
    }

    if ($("obProRamGateTag")) $("obProRamGateTag").textContent = draftEnv.gates.ramGatePct + "%";
    if ($("obProRamGateInput") && document.activeElement !== $("obProRamGateInput")) {
      $("obProRamGateInput").value = String(draftEnv.gates.ramGatePct);
    }
    document.querySelectorAll("[data-ob-env-ram]").forEach((btn) => {
      const active = Number(btn.getAttribute("data-ob-env-ram")) === draftEnv.gates.ramGatePct;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("obProCpuGateTag")) $("obProCpuGateTag").textContent = formatCpuGateLabel(draftEnv.gates.cpuGatePct);
    if ($("obProCpuGateInput") && document.activeElement !== $("obProCpuGateInput")) {
      if (draftEnv.gates.cpuGatePct === "off") {
        $("obProCpuGateInput").value = "";
        $("obProCpuGateInput").placeholder = "Off";
      } else {
        $("obProCpuGateInput").value = String(draftEnv.gates.cpuGatePct);
        $("obProCpuGateInput").placeholder = "85";
      }
    }
    document.querySelectorAll("[data-ob-env-cpu]").forEach((btn) => {
      const v = btn.getAttribute("data-ob-env-cpu");
      const active = (v === "off" && draftEnv.gates.cpuGatePct === "off") || (v !== "off" && Number(v) === draftEnv.gates.cpuGatePct);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("obProHeavyJobsTag")) $("obProHeavyJobsTag").textContent = formatHeavyJobsLabel(draftEnv.gates.maxHeavyJobs);
    if ($("obProHeavyJobsInput") && document.activeElement !== $("obProHeavyJobsInput")) {
      if (draftEnv.gates.maxHeavyJobs === "auto") {
        $("obProHeavyJobsInput").value = "";
        $("obProHeavyJobsInput").placeholder = "Auto";
      } else {
        $("obProHeavyJobsInput").value = String(draftEnv.gates.maxHeavyJobs);
        $("obProHeavyJobsInput").placeholder = "2";
      }
    }
    document.querySelectorAll("[data-ob-env-jobs]").forEach((btn) => {
      const v = btn.getAttribute("data-ob-env-jobs");
      const active = (v === "auto" && draftEnv.gates.maxHeavyJobs === "auto") || (v !== "auto" && Number(v) === draftEnv.gates.maxHeavyJobs);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("obProPrCapTag")) $("obProPrCapTag").textContent = formatPrCapLabel(draftEnv.gates.openPrCap);
    if ($("obProPrCapInput") && document.activeElement !== $("obProPrCapInput")) {
      if (draftEnv.gates.openPrCap === "unlimited") {
        $("obProPrCapInput").value = "";
        $("obProPrCapInput").placeholder = "∞";
      } else {
        $("obProPrCapInput").value = String(draftEnv.gates.openPrCap);
        $("obProPrCapInput").placeholder = "10";
      }
    }
    document.querySelectorAll("[data-ob-env-prcap]").forEach((btn) => {
      const v = btn.getAttribute("data-ob-env-prcap");
      const active = (v === "unlimited" && draftEnv.gates.openPrCap === "unlimited") || (v !== "unlimited" && Number(v) === draftEnv.gates.openPrCap);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("obProDiskGateTag")) $("obProDiskGateTag").textContent = formatDiskFreeGateLabel(draftEnv.gates.diskFreeGateGb);
    if ($("obProDiskGateInput") && document.activeElement !== $("obProDiskGateInput")) {
      if (draftEnv.gates.diskFreeGateGb === "auto") {
        $("obProDiskGateInput").value = "";
        $("obProDiskGateInput").placeholder = "Auto";
      } else {
        $("obProDiskGateInput").value = String(draftEnv.gates.diskFreeGateGb);
        $("obProDiskGateInput").placeholder = "25";
      }
    }
    document.querySelectorAll("[data-ob-env-disk]").forEach((btn) => {
      const v = btn.getAttribute("data-ob-env-disk");
      const active = (v === "auto" && draftEnv.gates.diskFreeGateGb === "auto") || (v !== "auto" && Number(v) === draftEnv.gates.diskFreeGateGb);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("obProGatesSummaryTag")) {
      $("obProGatesSummaryTag").textContent =
        "RAM " + draftEnv.gates.ramGatePct + "% · CPU " + formatCpuGateLabel(draftEnv.gates.cpuGatePct) + " · Disk " + formatDiskGateCompact(draftEnv.gates.diskFreeGateGb);
    }

    if ($("obProTailscaleToggle")) {
      $("obProTailscaleToggle").setAttribute("aria-checked", String(!!draftEnv.tailscale.enabled));
    }
    if ($("obProTailscaleHostsInput") && document.activeElement !== $("obProTailscaleHostsInput")) {
      $("obProTailscaleHostsInput").value = draftEnv.tailscale.hosts || "";
    }
    if ($("obProPhoneBridgeToggle")) {
      $("obProPhoneBridgeToggle").setAttribute("aria-checked", String(!!draftEnv.tailscale.phoneHttpsBridge));
    }
    if ($("obProTailscaleTag")) {
      $("obProTailscaleTag").textContent = draftEnv.tailscale.enabled
        ? (draftEnv.tailscale.phoneHttpsBridge ? "Mesh + Phone ON" : "Mesh ON")
        : "Mesh OFF";
      $("obProTailscaleTag").className = "tag mono " + (draftEnv.tailscale.enabled ? "ok" : "");
    }

    if ($("obProEncSummaryTag")) {
      const encMeta = ENCRYPTION_META[onboardingDraft.proEnc] || ENCRYPTION_META.keychain;
      $("obProEncSummaryTag").textContent = onboardingDraft.proEnc === "none" ? "None" : encMeta.label.split(" ")[0];
      $("obProEncSummaryTag").className = "tag mono " + encMeta.tagClass;
    }

    const enabledProvCount = state.providers.filter((p) => onboardingDraft.proProviders[p.id] !== false).length;
    if ($("obProProvidersSummaryTag")) {
      $("obProProvidersSummaryTag").textContent = enabledProvCount + "/" + state.providers.length + " on";
    }

    document.querySelectorAll("[data-ob-pro-enc]").forEach((btn) => {
      const enc = btn.getAttribute("data-ob-pro-enc");
      const active = enc === onboardingDraft.proEnc;
      btn.classList.toggle("is-active", active && enc !== "none");
      btn.classList.toggle("is-danger-active", active && enc === "none");
      btn.setAttribute("aria-checked", String(active));
    });
    if ($("obProEncWarn")) {
      $("obProEncWarn").classList.toggle("is-visible", onboardingDraft.proEnc === "none");
    }

    const provHost = $("obProProvidersList");
    if (provHost) {
      provHost.innerHTML = state.providers.map((p) => {
        const on = onboardingDraft.proProviders[p.id] !== false;
        return '<button class="ob-chip-btn' + (on ? " is-active" : "") + '" type="button" data-ob-pro-prov="' + escapeHtml(p.id) + '" aria-pressed="' + String(on) + '">' +
          '<span class="led ' + (on ? (p.color || "ok") : "") + '"></span>' +
          '<span>' + escapeHtml(p.name) + '</span>' +
          '</button>';
      }).join("");
    }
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

