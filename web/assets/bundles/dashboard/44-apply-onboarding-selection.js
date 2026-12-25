  function applyOnboardingSelection() {
    const targetMode = normalizePrefMode(onboardingDraft.mode) || "default";
    if (targetMode === "default") {
      state.simpleTempo = "safe";
      state.askClarifyByMode.default = true;
      syncComposerModelCascade("Auto", "Auto", "Auto");
      applyMode("default", { skipOnboardingSync: true });
      writeOnboardingCache({
        completed: true,
        skipped: false,
        mode: "default",
        updatedAt: Date.now()
      });
      closeOnboardingModal();
      showToast("Welcome to Fleet Watch — Default mode ready");
      return;
    }

    if (targetMode === "vibe") {
      state.simpleTempo = onboardingDraft.vibeAutoApprove ? "fast" : "safe";
      state.askClarifyByMode.vibe = !!onboardingDraft.vibeClarify;
      let fallback = "claude-sonnet-5-5";
      const provChoice = onboardingDraft.vibeProvider || "Auto";
      if (provChoice === "Claude") {
        syncComposerModelCascade("Claude", "Auto", "Auto");
      } else if (provChoice === "Codex") {
        syncComposerModelCascade("Codex", "Auto", "Auto");
        fallback = "gpt-6.2-sol";
      } else if (provChoice === "Gemini") {
        syncComposerModelCascade("Antigravity", "Auto", "Auto");
        fallback = "gemini-4-neon";
      } else if (provChoice === "Local Bonsai") {
        syncComposerModelCascade("Bonsai (Local)", "Bonsai 2.5 27B (Local)", "Auto");
        fallback = "bonsai-2.5-27b";
        const bonsai = state.providers.find((p) => p.id === "bonsai");
        if (bonsai) bonsai.enabledOnOverview = true;
      } else {
        syncComposerModelCascade("Auto", "Auto", "Auto");
      }
      setFallbackModel(fallback);
      applyMode("vibe", { skipOnboardingSync: true });
      renderOverviewProviders();
      renderCustomizeModal();
      writeOnboardingCache({
        completed: true,
        skipped: false,
        mode: "vibe",
        vibeAutoApprove: !!onboardingDraft.vibeAutoApprove,
        vibeClarify: !!onboardingDraft.vibeClarify,
        vibeProvider: provChoice,
        updatedAt: Date.now()
      });
      closeOnboardingModal();
      showToast("Vibe mode ready · " + provChoice + " · " + (state.simpleTempo === "fast" ? "Auto-approve ON" : "Safe tempo"));
      return;
    }

    // Engineer / Complex mode
    state.proEnv = cloneProEnv(onboardingDraft.proEnv);
    saveProEnv();
    setDelegationStreams(onboardingDraft.proStreams, true);
    setDelegationAgentCount(onboardingDraft.proAgents, true);
    setHooksEnabled(onboardingDraft.proHooks, true);
    setEncryptionMode(onboardingDraft.proEnc, true);
    state.providers.forEach((p) => {
      if (Object.prototype.hasOwnProperty.call(onboardingDraft.proProviders, p.id)) {
        p.enabledOnOverview = !!onboardingDraft.proProviders[p.id];
      }
    });
    saveCustomization();
    savePass3State();
    applyMode(targetMode, { skipOnboardingSync: true });
    renderOverviewProviders();
    renderCustomizeModal();
    renderUnderTheHoodCard();
    renderProEnvSettings();
    writeOnboardingCache({
      completed: true,
      skipped: false,
      mode: targetMode,
      proStreams: state.delegation.maxStreams,
      proAgents: state.delegation.agentCount,
      proHooks: !!state.hooksEnabled,
      proEnc: state.encryptionMode,
      updatedAt: Date.now()
    });
    closeOnboardingModal();
    showToast((MODE_LABELS[targetMode] || "Complex") + " mode configured · " + formatStreamsLabel(state.delegation.maxStreams) + " · " + formatAgentCountShort(
      state.delegation.agentCount) + " agents");
  }

  /* ──────────────────────────────────────────────────────────
     EVENT WIRING
     ────────────────────────────────────────────────────────── */
  function wireEvents() {
    // Honor ribbon
    $("honorEnterKeyBtn").addEventListener("click", () => {
      $("honorKeyBar").classList.toggle("is-open");
      if ($("honorKeyBar").classList.contains("is-open")) $("honorKeyInput").focus();
    });
    $("honorUnlockBtn").addEventListener("click", () => unlockLicense($("honorKeyInput").value));
    $("honorDismissBtn").addEventListener("click", () => {
      state.ribbonDismissed = true;
      $("honorRibbon").classList.add("is-hidden");
      showToast("Evaluation notice dismissed for this session");
    });

    // Mode toggle & Header Mode Switcher dropdown
    document.querySelectorAll("[data-set-mode]").forEach((btn) => {
      btn.addEventListener("click", () => applyMode(btn.getAttribute("data-set-mode")));
    });

    if ($("headerModeBtn") && $("headerModeMenu")) {
      $("headerModeBtn").addEventListener("click", (e) => {
        e.stopPropagation();
        const open = !$("headerModeMenu").classList.contains("is-open");
        if (open) closeTransientMenus();
        $("headerModeMenu").classList.toggle("is-open", open);
        $("headerModeBtn").setAttribute("aria-expanded", String(open));
      });
      document.addEventListener("click", (e) => {
        const wrap = $("headerModeWrap");
        if (wrap && !wrap.contains(e.target)) {
          closeHeaderModeMenu();
        }
      });
      document.addEventListener("keydown", (e) => {
        if (dismissOnEscape(e, $("headerModeMenu"))) {
          closeHeaderModeMenu();
        }
      });
    }

    if ($("modeMenuOnboardingBtn")) {
      $("modeMenuOnboardingBtn").addEventListener("click", () => {
        closeHeaderModeMenu();
        openOnboardingModal(state.mode);
      });
    }

    if ($("customizeOpenOnboardingBtn")) {
      $("customizeOpenOnboardingBtn").addEventListener("click", () => {
        closeCustomizeFw();
        openOnboardingModal(state.mode);
      });
    }

    if ($("customizeOpenModeBtn")) {
      $("customizeOpenModeBtn").addEventListener("click", () => {
        closeCustomizeFw();
        openSettings("general");
      });
    }

    if ($("settingsOpenOnboardingBtn")) {
      $("settingsOpenOnboardingBtn").addEventListener("click", () => {
        $("settingsBackdrop").classList.remove("is-open");
        openOnboardingModal(state.mode);
      });
    }

    // First-Run Experience-Level Onboarding Modal wiring
    document.querySelectorAll("[data-ob-mode]").forEach((card) => {
      card.addEventListener("click", () => {
        onboardingDraft.mode = card.getAttribute("data-ob-mode") || "simple";
        renderOnboardingModal();
      });
    });

    if ($("obVibeAutoApproveToggle")) {
      $("obVibeAutoApproveToggle").addEventListener("click", () => {
        onboardingDraft.vibeAutoApprove = !onboardingDraft.vibeAutoApprove;
        renderOnboardingModal();
      });
    }

    if ($("obVibeClarifyToggle")) {
      $("obVibeClarifyToggle").addEventListener("click", () => {
        onboardingDraft.vibeClarify = !onboardingDraft.vibeClarify;
        renderOnboardingModal();
      });
    }

    document.querySelectorAll("[data-ob-vibe-prov]").forEach((chip) => {
      chip.addEventListener("click", () => {
        onboardingDraft.vibeProvider = chip.getAttribute("data-ob-vibe-prov") || "Auto";
        renderOnboardingModal();
      });
    });

    if ($("obProStreamsInput")) {
      $("obProStreamsInput").addEventListener("input", (e) => {
        const n = parseInt(e.target.value, 10);
        if (!isNaN(n)) {
          onboardingDraft.proStreams = String(Math.max(1, Math.min(32, n)));
          renderOnboardingModal();
        }
      });
    }
    document.querySelectorAll("[data-ob-pro-streams]").forEach((btn) => {
      btn.addEventListener("click", () => {
        onboardingDraft.proStreams = btn.getAttribute("data-ob-pro-streams") || "4";
        renderOnboardingModal();
      });
    });

    if ($("obProAgentsInput")) {
      $("obProAgentsInput").addEventListener("input", (e) => {
        const raw = String(e.target.value || "").trim();
        if (!raw) {
          onboardingDraft.proAgents = "auto";
          renderOnboardingModal();
          return;
        }
        const n = parseInt(raw, 10);
        if (!isNaN(n)) {
          onboardingDraft.proAgents = Math.max(1, Math.min(64, n));
          renderOnboardingModal();
        }
      });
    }
    document.querySelectorAll("[data-ob-pro-agents]").forEach((btn) => {
      btn.addEventListener("click", () => {
        onboardingDraft.proAgents = normalizeAgentCount(btn.getAttribute("data-ob-pro-agents"));
        renderOnboardingModal();
      });
    });

    if ($("obProHooksToggle")) {
      $("obProHooksToggle").addEventListener("click", () => {
        onboardingDraft.proHooks = !onboardingDraft.proHooks;
        renderOnboardingModal();
      });
    }

    // Pass #6: Pro Onboarding Step 2 Operator Envelope wiring
    if ($("obProGranularHooksList")) {
      $("obProGranularHooksList").addEventListener("click", (e) => {
        const btn = e.target.closest("[data-ob-env-hook]");
        if (!btn) return;
        const key = btn.getAttribute("data-ob-env-hook");
        onboardingDraft.proEnv.hooks[key] = !(onboardingDraft.proEnv.hooks[key] !== false);
        if (onboardingDraft.proEnv.hooks[key]) onboardingDraft.proHooks = true;
        renderOnboardingModal();
      });
    }
    if ($("obProComputeFleetGrid")) {
      $("obProComputeFleetGrid").addEventListener("click", (e) => {
        const btn = e.target.closest("[data-ob-env-compute]");
        if (!btn) return;
        const key = btn.getAttribute("data-ob-env-compute");
        onboardingDraft.proEnv.computeFleet[key] = !onboardingDraft.proEnv.computeFleet[key];
        renderOnboardingModal();
      });
    }
    const syncObGateToSettings = (key, val) => {
      onboardingDraft.proEnv.gates[key] = val;
      if (state.proEnv && state.proEnv.gates) {
        state.proEnv.gates[key] = val;
        saveProEnv();
        renderProEnvSettings();
      }
      renderOnboardingModal();
    };
    if ($("obProRamGateInput")) {
      $("obProRamGateInput").addEventListener("change", (e) => {
        syncObGateToSettings("ramGatePct", normalizeRamGate(e.target.value));
      });
    }
    document.querySelectorAll("[data-ob-env-ram]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncObGateToSettings("ramGatePct", normalizeRamGate(btn.getAttribute("data-ob-env-ram")));
      });
    });
    if ($("obProCpuGateInput")) {
      $("obProCpuGateInput").addEventListener("change", (e) => {
        syncObGateToSettings("cpuGatePct", normalizeCpuGate(e.target.value));
      });
    }
    document.querySelectorAll("[data-ob-env-cpu]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncObGateToSettings("cpuGatePct", normalizeCpuGate(btn.getAttribute("data-ob-env-cpu")));
      });
    });
    if ($("obProHeavyJobsInput")) {
      $("obProHeavyJobsInput").addEventListener("change", (e) => {
        syncObGateToSettings("maxHeavyJobs", normalizeHeavyJobs(e.target.value));
      });
    }
    document.querySelectorAll("[data-ob-env-jobs]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncObGateToSettings("maxHeavyJobs", normalizeHeavyJobs(btn.getAttribute("data-ob-env-jobs")));
      });
    });
    if ($("obProPrCapInput")) {
      $("obProPrCapInput").addEventListener("change", (e) => {
        syncObGateToSettings("openPrCap", normalizePrCap(e.target.value));
      });
    }
    document.querySelectorAll("[data-ob-env-prcap]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncObGateToSettings("openPrCap", normalizePrCap(btn.getAttribute("data-ob-env-prcap")));
      });
    });
    if ($("obProDiskGateInput")) {
      $("obProDiskGateInput").addEventListener("change", (e) => {
        syncObGateToSettings("diskFreeGateGb", normalizeDiskFreeGate(e.target.value));
      });
    }
    document.querySelectorAll("[data-ob-env-disk]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncObGateToSettings("diskFreeGateGb", normalizeDiskFreeGate(btn.getAttribute("data-ob-env-disk")));
      });
    });
    if ($("obProTailscaleToggle")) {
      $("obProTailscaleToggle").addEventListener("click", () => {
        onboardingDraft.proEnv.tailscale.enabled = !onboardingDraft.proEnv.tailscale.enabled;
        renderOnboardingModal();
      });
    }
    if ($("obProTailscaleHostsInput")) {
      $("obProTailscaleHostsInput").addEventListener("input", (e) => {
        onboardingDraft.proEnv.tailscale.hosts = String(e.target.value || "").slice(0, 240);
      });
    }
    if ($("obProPhoneBridgeToggle")) {
      $("obProPhoneBridgeToggle").addEventListener("click", () => {
        onboardingDraft.proEnv.tailscale.phoneHttpsBridge = !onboardingDraft.proEnv.tailscale.phoneHttpsBridge;
        renderOnboardingModal();
      });
    }

    document.querySelectorAll("[data-ob-pro-enc]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const enc = btn.getAttribute("data-ob-pro-enc");
        if (ENCRYPTION_META[enc]) {
          onboardingDraft.proEnc = enc;
          renderOnboardingModal();
        }
      });
    });

    if ($("obProProvidersList")) {
      $("obProProvidersList").addEventListener("click", (e) => {
        const chip = e.target.closest("[data-ob-pro-prov]");
        if (!chip) return;
        const pid = chip.getAttribute("data-ob-pro-prov");
        onboardingDraft.proProviders[pid] = onboardingDraft.proProviders[pid] === false ? true : false;
        renderOnboardingModal();
      });
    }

    if ($("onboardingCloseXBtn")) {
      $("onboardingCloseXBtn").addEventListener("click", skipOnboarding);
    }
    if ($("onboardingSkipBtn")) {
      $("onboardingSkipBtn").addEventListener("click", skipOnboarding);
    }
    if ($("onboardingBackBtn")) {
      $("onboardingBackBtn").addEventListener("click", () => {
        onboardingDraft.step = Math.max(1, (onboardingDraft.step || 1) - 1);
        renderOnboardingModal();
      });
    }
    if ($("onboardingFinishOnlyBtn")) {
      $("onboardingFinishOnlyBtn").addEventListener("click", () => finishOnboardingV13(false));
    }
    if ($("onboardingPrimaryBtn")) {
      $("onboardingPrimaryBtn").addEventListener("click", () => {
        if (onboardingDraft.step === 1) {
          onboardingDraft.step = 2;
          renderOnboardingModal();
        } else if (onboardingDraft.step === 2) {
          onboardingDraft.step = 3;
          renderOnboardingModal();
        } else {
          finishOnboardingV13(true);
        }
      });
    }
    if ($("onboardingBackdrop")) {
      $("onboardingBackdrop").addEventListener("click", (e) => {
        if (e.target === $("onboardingBackdrop")) {
          skipOnboarding();
        }
      });
    }
    document.addEventListener("keydown", (e) => {
      if (dismissOnEscape(e, $("onboardingBackdrop"))) {
        skipOnboarding();
      }
    });

    // 5-Tab navigation (desktop + mobile)
    document.querySelectorAll("[data-tab]").forEach((btn) => {
      btn.addEventListener("click", () => switchTab(btn.getAttribute("data-tab")));
    });

    // Fleet sub-tabs
    document.querySelectorAll("[data-fleet-sub]").forEach((btn) => {
      btn.addEventListener("click", () => switchFleetSub(btn.getAttribute("data-fleet-sub")));
    });

    // Simple Safe / Fast rocker (persisted via /v1/toggles)
    async function persistBuildTempo(nextTempo) {
      state.simpleTempo = nextTempo;
      renderOverviewStatus();
      const tag = $("buildTempoSyncTag");
      if (tag) tag.textContent = "Saving…";
      try {
        const res = await fetch("/v1/toggles", {
          method: "PATCH",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ build_tempo: nextTempo })
        });
        if (!res.ok) throw new Error();
        if (tag) { tag.textContent = "Synced"; tag.classList.add("ok"); }
        showToast("Build Tempo saved: " + (nextTempo === "fast" ? "Fast" : "Safe"));
      } catch (_) {
        if (tag) { tag.textContent = "Local only"; tag.classList.remove("ok"); }
        showToast("Switched to " + (nextTempo === "fast" ? "Fast" : "Safe") + " mode (local only)");
      }
    }
    $("paceSafeBtn").addEventListener("click", () => { persistBuildTempo("safe"); });
    $("paceFastBtn").addEventListener("click", () => { persistBuildTempo("fast"); });
    fetch("/v1/toggles", { cache: "no-store", credentials: "same-origin" })
      .then(r => r.ok ? r.json() : null)
      .then(body => {
        const saved = body && body.toggles && body.toggles.build_tempo;
        if (saved === "safe" || saved === "fast") {
          state.simpleTempo = saved;
          renderOverviewStatus();
        }
        const tag = $("buildTempoSyncTag");
        if (tag) { tag.textContent = "Synced"; tag.classList.add("ok"); }
      })
      .catch(() => {
        const tag = $("buildTempoSyncTag");
        if (tag) { tag.textContent = "Local only"; tag.classList.remove("ok"); }
      });

    // Pro Overview RAG trace (3D Orbit lives solely on its dedicated Orbit tab)
    if ($("openOrbitBtn")) {
      $("openOrbitBtn").addEventListener("click", () => {
        switchTab("constellation");
      });
    }
    if ($("ragRunTraceBtn")) {
      $("ragRunTraceBtn").addEventListener("click", () => fetchLive(true));
    }

    // Composer controls + Goal-First starters & live clarity
    $("composerSendBtn").addEventListener("click", () => {
    const viewedTurn = window.__fwWorkingTurn;
    if (stopActivePrompt(viewedTurn)) return;
    submitComposer();
  });
    $("composerTextarea").addEventListener("input", updateGoalClarity);
    $("composerTextarea").addEventListener("change", updateGoalClarity);
