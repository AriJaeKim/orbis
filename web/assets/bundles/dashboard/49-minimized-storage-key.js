    if ($("settingsCompanionAvatarFile")) {
      $("settingsCompanionAvatarFile").addEventListener("change", (e) => {
        const file = e.target.files && e.target.files[0];
        if (!file) return;
        if (file.size > COMPANION_AVATAR_MAX_BYTES) {
          showToast("Avatar image exceeds 512 KiB local limit");
          e.target.value = "";
          return;
        }
        const reader = new FileReader();
        reader.onload = () => {
          const dataUrl = String(reader.result || "");
          if (!isLocalImage(dataUrl)) return;
          try {
            window.localStorage.setItem(COMPANION_AVATAR_STORAGE_KEY, dataUrl);
          } catch (_) {
            showToast("Browser storage full — try a smaller avatar");
            return;
          }
          state.companionAvatar = "custom";
          renderCompanionWidget();
          saveLivePrefs();
          showToast("Custom local companion avatar set");
        };
        reader.readAsDataURL(file);
      });
    }
    if ($("settingsClearCompanionAvatarBtn")) {
      $("settingsClearCompanionAvatarBtn").addEventListener("click", () => {
        try { window.localStorage.removeItem(COMPANION_AVATAR_STORAGE_KEY); } catch (_) {}
        if ($("settingsCompanionAvatarFile")) $("settingsCompanionAvatarFile").value = "";
        if (state.companionAvatar === "custom") state.companionAvatar = "sakura";
        renderCompanionWidget();
        saveLivePrefs();
        showToast("Custom companion avatar cleared");
      });
    }
    if ($("settingsCompanionNameInput")) {
      $("settingsCompanionNameInput").addEventListener("input", (e) => {
        state.companionName = String(e.target.value || "").slice(0, 24) || "Mika";
        renderCompanionWidget();
        saveLivePrefs();
      });
    }
    if ($("settingsCompanionPersonaInput")) {
      $("settingsCompanionPersonaInput").addEventListener("input", (e) => {
        state.companionPersona = String(e.target.value || "").slice(0, 80);
        renderCompanionWidget();
        saveLivePrefs();
      });
    }
    if ($("companionCustomizeBtn")) {
      $("companionCustomizeBtn").addEventListener("click", (e) => {
        e.stopPropagation();
        openSettings("appearance");
        const grp = $("settingsCompanionGroup");
        if (grp && grp.scrollIntoView) {
          window.requestAnimationFrame(() => grp.scrollIntoView({ behavior: "smooth", block: "nearest" }));
        }
      });
    }
    if ($("companionChatForm")) {
      $("companionChatForm").addEventListener("submit", (e) => {
        e.preventDefault();
        const inp = $("companionChatInput");
        if (!inp) return;
        const txt = inp.value.trim();
        if (!txt) return;
        inp.value = "";
        handleCompanionChat(txt);
      });
    }
    document.querySelectorAll("[data-companion-prompt]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const key = btn.getAttribute("data-companion-prompt");
        const map = { status: "How is fleet status looking?", quota: "Check Claude & Codex quota", queue: "What is in the CORE queue?" };
        handleCompanionChat(map[key] || key);
      });
    });

    // Engine page shortcuts & diagnostics reset
    if ($("engineJumpSafetyBtn")) {
      $("engineJumpSafetyBtn").addEventListener("click", () => { closeSettings(); switchTab("safety"); });
    }
    if ($("engineJumpHooksBtn")) {
      $("engineJumpHooksBtn").addEventListener("click", () => { closeSettings(); switchTab("fleet"); switchFleetSub("pipeline"); });
    }
    if ($("engineRefreshLiveBtn")) {
      $("engineRefreshLiveBtn").addEventListener("click", () => {
        fetchLive(true);
        if (typeof hydrateDefaultModelFromDaemon === "function") void hydrateDefaultModelFromDaemon();
        if (typeof hydrateOpenPrCapFromDaemon === "function") void hydrateOpenPrCapFromDaemon();
        if (typeof hydrateSafetyGuardrailsFromDaemon === "function") void hydrateSafetyGuardrailsFromDaemon();
      });
    }
    if ($("engineResetAppearanceBtn")) {
      $("engineResetAppearanceBtn").addEventListener("click", () => {
        try {
          window.localStorage.removeItem(WALLPAPER_STORAGE_KEY);
          window.localStorage.removeItem(COMPANION_AVATAR_STORAGE_KEY);
        } catch (_) {}
        state.backgroundStyle = "solid";
        state.bgBlurPx = 6;
        state.bgDimPct = 45;
        state.companionEnabled = false;
        state.companionAvatar = "sakura";
        state.companionName = "Mika";
        state.companionPersona = "Calm co-pilot · cheers wins, flags quota holds";
        applyTheme("obsidian", { skipSave: true });
        applyBackgroundSettings({ skipSave: true });
        renderCompanionWidget();
        saveLivePrefs();
        showToast("Appearance & Companion reset to defaults");
      });
    }

    $("settingsFlashyToggle").addEventListener("click", () => {
      applyFlashy(!state.flashy);
    });

    if ($("settingsOrbitThreadsToggle")) {
      $("settingsOrbitThreadsToggle").addEventListener("click", () => {
        applyShowOrbitThreads(!state.showOrbitThreads);
        showToast(state.showOrbitThreads ? "Active threads shown in Orbis" : "Active threads hidden in Orbis");
      });
    }

    if ($("settingsMuteOfflineOrbitToggle")) {
      $("settingsMuteOfflineOrbitToggle").addEventListener("click", () => {
        applyMuteOfflineOrbit(!state.muteOfflineOrbit);
        showToast(state.muteOfflineOrbit ? "Offline Orbis nodes muted" : "Offline Orbis nodes unmuted");
      });
    }

    if ($("orb-btn-legend")) {
      $("orb-btn-legend").addEventListener("click", () => {
        applyShowOrbitLegend(!state.showOrbitLegend);
      });
    }

    if ($("orb-btn-live-feed")) {
      $("orb-btn-live-feed").addEventListener("click", () => {
        applyOrbitLiveFeedOpen(!state.orbitLiveFeedOpen);
      });
    }

    if ($("orbLiveFeedCloseBtn")) {
      $("orbLiveFeedCloseBtn").addEventListener("click", (e) => {
        e.stopPropagation();
        applyOrbitLiveFeedOpen(false);
      });
    }

    if ($("settingsOrbitRingOrderList")) {
      $("settingsOrbitRingOrderList").addEventListener("change", (e) => {
        const sel = e.target.closest(".orbit-ring-select");
        if (!sel) return;
        const slotIdx = Number(sel.getAttribute("data-ring-slot"));
        const chosen = sel.value;
        if (isNaN(slotIdx) || slotIdx < 0 || slotIdx > 2 || !ORBIT_RING_GROUPS[chosen]) return;
        const cur = normalizeOrbitRingOrder(state.orbitRingOrder);
        const existingIdx = cur.indexOf(chosen);
        if (existingIdx !== -1 && existingIdx !== slotIdx) {
          const prev = cur[slotIdx];
          cur[slotIdx] = chosen;
          cur[existingIdx] = prev;
        } else {
          cur[slotIdx] = chosen;
        }
        applyOrbitRingOrder(cur);
        showToast("Orbis rings: " + cur.map((k) => ORBIT_RING_GROUPS[k].name).join(" → "));
      });
      $("settingsOrbitRingOrderList").addEventListener("click", (e) => {
        const btn = e.target.closest("[data-ring-move]");
        if (!btn || btn.disabled) return;
        const slotIdx = Number(btn.getAttribute("data-ring-slot"));
        const delta = Number(btn.getAttribute("data-ring-move"));
        const targetIdx = slotIdx + delta;
        if (isNaN(slotIdx) || isNaN(targetIdx) || targetIdx < 0 || targetIdx > 2) return;
        const cur = normalizeOrbitRingOrder(state.orbitRingOrder);
        const tmp = cur[slotIdx];
        cur[slotIdx] = cur[targetIdx];
        cur[targetIdx] = tmp;
        applyOrbitRingOrder(cur);
        showToast("Orbis rings: " + cur.map((k) => ORBIT_RING_GROUPS[k].name).join(" → "));
      });
    }

    if ($("settingsOrbitRingResetBtn")) {
      $("settingsOrbitRingResetBtn").addEventListener("click", () => {
        applyOrbitRingOrder(DEFAULT_ORBIT_RING_ORDER);
        showToast("Orbis ring order reset to default");
      });
    }

    if ($("orb-btn-threads")) {
      $("orb-btn-threads").addEventListener("click", () => {
        applyShowOrbitThreads(!state.showOrbitThreads);
        showToast(state.showOrbitThreads ? "Active threads shown in Orbis" : "Active threads hidden in Orbis");
      });
    }

    if ($("settingsBuiltinProvidersList")) {
      $("settingsBuiltinProvidersList").addEventListener("click", (e) => {
        const btn = e.target.closest("[data-toggle-provider]");
        if (!btn) return;
        toggleBuiltinProvider(btn.getAttribute("data-toggle-provider"));
      });
    }

    if ($("settingsCustomProvidersList")) {
      $("settingsCustomProvidersList").addEventListener("click", (e) => {
        const btn = e.target.closest("[data-remove-custom-provider]");
        if (!btn) return;
        removeCustomProvider(btn.getAttribute("data-remove-custom-provider"));
      });
    }

    if ($("settingsProvidersAddUniversalBtn")) {
      $("settingsProvidersAddUniversalBtn").addEventListener("click", () => {
        const fold = $("settingsUniversalProviderFold");
        if (fold) fold.open = true;
        const card = $("fwWaveAProvidersCard");
        if (card && typeof card.scrollIntoView === "function") card.scrollIntoView({ behavior: "smooth", block: "start" });
      });
    }

    if ($("customizeOpenProvidersBtn")) {
      $("customizeOpenProvidersBtn").addEventListener("click", () => {
        closeCustomizeFw();
        openSettings("providers");
        const grp = $("settingsProvidersGroup");
        if (grp && typeof grp.scrollIntoView === "function") {
          window.requestAnimationFrame(() => grp.scrollIntoView({ behavior: "smooth", block: "start" }));
        }
      });
    }

    wireFallbackModels();

    function runSettingsCustom(cmd) {
      const res = applyCustomCommand(cmd);
      const box = $("settingsReceipt");
      box.classList.add("is-open");
      if (res.handled) {
        box.textContent = "Applied: " + res.changes.join(" · ");
      } else {
        box.textContent = "Saved locally (unapplied rule): \"" + cmd.slice(0, 60) + "\"";
      }
      showToast(box.textContent);
    }

    $("settingsCustomApply").addEventListener("click", () => {
      const val = $("settingsCustomInput").value.trim();
      if (!val) return;
      runSettingsCustom(val);
      $("settingsCustomInput").value = "";
    });

    document.querySelectorAll("[data-custom-chip]").forEach((chip) => {
      chip.addEventListener("click", () => {
        const cmd = chip.getAttribute("data-custom-chip");
        $("settingsCustomInput").value = cmd;
        runSettingsCustom(cmd);
      });
    });

    if ($("settingsLicenseBtn")) $("settingsLicenseBtn").addEventListener("click", () => {
      unlockLicense($("settingsLicenseInput") ? $("settingsLicenseInput").value : "");
    });

    // Pass #5: Important-Only Inbox drawer events
    if ($("openInboxBtn")) $("openInboxBtn").addEventListener("click", openInbox);
    if ($("closeInboxBtn")) $("closeInboxBtn").addEventListener("click", closeInbox);
    if ($("inboxBackdrop")) {
      $("inboxBackdrop").addEventListener("click", (e) => {
        if (e.target === $("inboxBackdrop")) closeInbox();
      });
    }
    document.querySelectorAll("[data-inbox-filter]").forEach((btn) => {
      btn.addEventListener("click", () => {
        state.inboxFilter = btn.getAttribute("data-inbox-filter") || "all";
        saveInbox();
        renderInbox();
      });
    });
    if ($("inboxMarkAllReadBtn")) {
      $("inboxMarkAllReadBtn").addEventListener("click", () => {
        state.inboxItems.forEach((it) => { it.unread = false; });
        saveInbox();
        renderInbox();
        showToast("All important inbox items marked read");
      });
    }
    if ($("fwSafetyTeamGateDetails")) {
      $("fwSafetyTeamGateDetails").addEventListener("toggle", () => {
        if ($("fwSafetyTeamGateDetails").open && $("safetyTeamGatePanel")) {
          $("safetyTeamGatePanel").hidden = false;
          if ($("safetyTeamGateBody") && liveData && liveData.team_gate) $("safetyTeamGateBody").innerHTML = renderTeamGatePoolsMarkup(liveData.team_gate);
        }
      });
    }
    if ($("inboxResetBtn")) {
      $("inboxResetBtn").addEventListener("click", () => {
        state.inboxFilter = "all";
        saveInbox();
        renderInbox();
        refreshInboxDrawer(true);
      });
    }
    if ($("inboxList")) {
      $("inboxList").addEventListener("click", (e) => {
        const btn = e.target.closest("[data-inbox-action]");
        if (!btn) return;
        const action = btn.getAttribute("data-inbox-action");
        const id = btn.getAttribute("data-inbox-id");
        const item = state.inboxItems.find((it) => it.id === id);
        if (!item) return;
        if (action === "toggle-read") {
          item.unread = !item.unread;
        } else {
          if (item.needs_response !== true) return;
          const status = {approve: "approved", deny: "denied", recommended: "recommended"}[action];
          if (!["approved", "denied", "recommended"].includes(status)) return;
          item.status = status;
          item.unread = false;
          showToast(status[0].toUpperCase() + status.slice(1) + ": " + item.title);
        }
        saveInbox();
        renderInbox();
      });
    }

    // Pass #5: Prioritization Graph & MVP Timeline events
    if ($("prioDaysSlider")) {
      $("prioDaysSlider").addEventListener("input", (e) => {
        state.prioritization.targetDays = Math.max(3, Math.min(30, parseInt(e.target.value, 10) || 10));
        renderPrioritizationPanel();
      });
    }
    if ($("prioAgentsSlider")) {
      $("prioAgentsSlider").addEventListener("input", (e) => {
        const val = Math.max(1, Math.min(16, parseInt(e.target.value, 10) || AUTO_EFFECTIVE_AGENTS));
        state.prioritization.parallelAgents = val;
        state.delegation.agentCount = val;
        savePass3State();
        renderDelegation();
        renderPrioritizationPanel();
      });
    }
    if ($("prioResetBtn")) {
      $("prioResetBtn").addEventListener("click", () => {
        state.prioritization.targetDays = 10;
        state.delegation.agentCount = "auto";
        state.prioritization.parallelAgents = getEffectiveAgentCount("auto");
        state.prioritization.pinnedIds = [];
        state.prioritization.selectedId = "prio-core-ux";
        savePass3State();
        renderDelegation();
        renderPrioritizationPanel();
        showToast("Prioritization & MVP timeline reset");
      });
    }
    if ($("prioGraphSvg")) {
      const handleNodeActivate = (nodeEl) => {
        const id = nodeEl.getAttribute("data-prio-node");
        if (!id) return;
        if (state.prioritization.selectedId === id) {
          togglePrioritizationPin(id);
        } else {
          state.prioritization.selectedId = id;
          renderPrioritizationPanel();
        }
      };
      $("prioGraphSvg").addEventListener("click", (e) => {
        const node = e.target.closest("[data-prio-node]");
        if (node) handleNodeActivate(node);
      });
      $("prioGraphSvg").addEventListener("keydown", (e) => {
        if (e.key === "Enter" || e.key === " ") {
          const node = e.target.closest("[data-prio-node]");
          if (node) {
            e.preventDefault();
            handleNodeActivate(node);
          }
        }
      });
    }
    if ($("prioDetailBar")) {
      $("prioDetailBar").addEventListener("click", (e) => {
        const pinBtn = e.target.closest("[data-prio-pin]");
        if (pinBtn) {
          togglePrioritizationPin(pinBtn.getAttribute("data-prio-pin"));
        }
      });
    }
    [$("prioInMvpList"), $("prioDeferredList")].forEach((host) => {
      if (!host) return;
      host.addEventListener("click", (e) => {
        const row = e.target.closest("[data-prio-list-item]");
        if (!row) return;
        const id = row.getAttribute("data-prio-list-item");
        if (state.prioritization.selectedId === id) {
          togglePrioritizationPin(id);
        } else {
          state.prioritization.selectedId = id;
          renderPrioritizationPanel();
        }
      });
    });
  }

  /* ──────────────────────────────────────────────────────────
     PASS #8 + #10: UNIVERSAL MINIMIZE/EXPAND, GUIDE DISMISS,
     ORBIT & FLEET NODES ? GUIDE
     ────────────────────────────────────────────────────────── */
  const MINIMIZED_STORAGE_KEY = "fw_live_minimized_v1";
  const ORBIT_GUIDE_SEEN_KEY = "fw_live_orbit_guide_seen_v1";
  const GUIDE_DISMISSED_STORAGE_KEY = "fw_live_guide_dismissed_v1";
  let minimizedMap = {};

  function isGuideDismissed() {
    try {
      return window.localStorage.getItem(GUIDE_DISMISSED_STORAGE_KEY) === "1";
    } catch (_) {
      return false;
    }
  }

  function applyGuideDismissedState() {
    const card = $("proGuidanceCard");
    if (card) {
      card.classList.toggle("is-dismissed", isGuideDismissed());
    }
  }

  function setGuideDismissed(dismissed) {
    try {
      if (dismissed) {
        window.localStorage.setItem(GUIDE_DISMISSED_STORAGE_KEY, "1");
      } else {
        window.localStorage.removeItem(GUIDE_DISMISSED_STORAGE_KEY);
      }
    } catch (_) {
      // Ignore storage errors
    }
    applyGuideDismissedState();
  }

