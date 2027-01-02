    $("fleetOpenDelegateSettings").addEventListener("click", () => {
      openSettings("engine");
      const group = $("settingsDelegationGroup");
      if (!group) return;
      group.querySelector(".fw-sg-chevron-btn[aria-expanded='false']")?.click();
      window.requestAnimationFrame(() => {
        group.scrollIntoView?.({ behavior: "smooth", block: "start" });
        group.classList.add("is-orbit-highlight");
        window.setTimeout(() => group.classList.remove("is-orbit-highlight"), 1800);
      });
    });

    // Maximize Token Mode controls (Overview + Timeline + Settings)
    if ($("ovMaxTokenToggle")) {
      $("ovMaxTokenToggle").addEventListener("click", () => {
        setMaxUsageEnabled(!state.maximizeUsage.enabled);
      });
    }
    wireDestinations();
    function openUsageLimits(event) {
      // The legacy projects add-on also intercepts the Levers button.
      event?.stopImmediatePropagation();
      closeSettings();
      switchTab("limits");
      const details = $("timelineQuotaDetails");
      if (details) details.open = true;
      const card = $("maximizeUsageCard");
      card?.classList.remove("is-collapsed-in-new");
      $("newAdvancedQuotasToggle")?.setAttribute("aria-expanded", "true");
      window.requestAnimationFrame(() => (card || details)?.scrollIntoView?.({ block: "start" }));
    }
    $("ovMaxTokenOpenTimelineBtn")?.addEventListener("click", openUsageLimits, true);
    $("settingsOpenQuotasBtn").addEventListener("click", openUsageLimits);
    $("maxuMasterToggle").addEventListener("click", () => {
      setMaxUsageEnabled(!state.maximizeUsage.enabled);
    });
    $("settingsMaxUsageToggle").addEventListener("click", () => {
      setMaxUsageEnabled(!state.maximizeUsage.enabled);
    });
    document.querySelectorAll("[data-maxu-mod]").forEach((btn) => {
      btn.addEventListener("click", () => {
        toggleMaxUsageModule(btn.getAttribute("data-maxu-mod"));
      });
    });
    // Customize FW Modal / Drawer (composer button + Overview Providers header shortcut)
    $("customizeFwBtn")?.addEventListener("click", () => {
      openCustomizeFw("blocks");
    });
    if ($("overviewCustomizeProvidersBtn")) {
      $("overviewCustomizeProvidersBtn").addEventListener("click", () => {
        openCustomizeFw("providers");
      });
    }
    $("closeCustomizeFwBtn")?.addEventListener("click", closeCustomizeFw);
    $("doneCustomizeFwBtn")?.addEventListener("click", closeCustomizeFw);
    $("customizeFwBackdrop")?.addEventListener("click", (e) => {
      if (e.target === $("customizeFwBackdrop")) closeCustomizeFw();
    });
    document.addEventListener("keydown", (e) => {
      if ($("customizeFwBackdrop") && dismissOnEscape(e, $("customizeFwBackdrop"))) {
        closeCustomizeFw();
      }
    });

    // Overview block visibility toggles & Guide banner restore inside Customize FW and Settings
    const handleOverviewBlockToggleClick = (e) => {
      const restoreBtn = e.target.closest("[data-cfw-guide-restore], #cfwRestoreGuideBtn");
      if (restoreBtn) {
        setGuideDismissed(false);
        state.overviewBlocks.statusBanner = true;
        saveCustomization();
        applyOverviewBlockVisibility();
        renderCustomizeModal();
        showToast("Guide banner restored on Overview");
        return;
      }
      const guideToggle = e.target.closest("[data-cfw-guide-toggle], #cfwGuideBannerToggle");
      if (guideToggle) {
        setGuideDismissed(true);
        renderCustomizeModal();
        showToast("Guide banner dismissed");
        return;
      }
      const btn = e.target.closest("[data-cfw-block]");
      if (!btn) return;
      const key = btn.getAttribute("data-cfw-block");
      state.overviewBlocks[key] = !state.overviewBlocks[key];
      if (key === "statusBanner" && state.overviewBlocks[key]) {
        setGuideDismissed(false);
      }
      saveCustomization();
      applyOverviewBlockVisibility();
      renderCustomizeModal();
    };
    if ($("customizeBlocksList")) {
      $("customizeBlocksList").addEventListener("click", handleOverviewBlockToggleClick);
    }
    if ($("settingsOverviewBlocksList")) {
      $("settingsOverviewBlocksList").addEventListener("click", handleOverviewBlockToggleClick);
    }

    // Off while the daemon answers. A failed change can leave the row as it was, so turn it on again.
    const disableDuring = (btn, change) => {
      btn.disabled = true;
      return change.finally(() => { btn.disabled = false; });
    };

    // Provider toggle, reorder, and custom-provider delete (synced 2-way between Customize FW & Settings)
    const handleCustomizeProviderListClick = (e) => {
      const toggleBtn = e.target.closest("[data-cfw-prov-toggle]");
      if (toggleBtn) {
        const pid = toggleBtn.getAttribute("data-cfw-prov-toggle");
        const prov = state.providers.find((x) => x.id === pid);
        if (prov) {
          prov.enabledOnOverview = prov.enabledOnOverview === false ? true : false;
          saveCustomization();
          renderOverviewStatus();
          renderQuotas();
          renderCustomizeModal();
        }
        return;
      }

      const upBtn = e.target.closest("[data-cfw-prov-up]");
      if (upBtn) {
        const pid = upBtn.getAttribute("data-cfw-prov-up");
        const idx = state.providers.findIndex((x) => x.id === pid);
        if (idx > 0) {
          const tmp = state.providers[idx - 1];
          state.providers[idx - 1] = state.providers[idx];
          state.providers[idx] = tmp;
          saveCustomization();
          renderOverviewStatus();
          renderQuotas();
          renderCustomizeModal();
        }
        return;
      }

      const downBtn = e.target.closest("[data-cfw-prov-down]");
      if (downBtn) {
        const pid = downBtn.getAttribute("data-cfw-prov-down");
        const idx = state.providers.findIndex((x) => x.id === pid);
        if (idx >= 0 && idx < state.providers.length - 1) {
          const tmp = state.providers[idx + 1];
          state.providers[idx + 1] = state.providers[idx];
          state.providers[idx] = tmp;
          saveCustomization();
          renderOverviewStatus();
          renderQuotas();
          renderCustomizeModal();
        }
        return;
      }

      const syncBtn = e.target.closest("[data-cfw-prov-sync]");
      if (syncBtn) {
        const prov = state.providers.find((x) => x.id === syncBtn.getAttribute("data-cfw-prov-sync") && x.custom);
        if (prov) {
          disableDuring(syncBtn, syncCustomProvider(prov))
            .then((ok) => { if (ok) showToast("Saved " + prov.name + " to the daemon"); });
        }
        return;
      }

      const delBtn = e.target.closest("[data-cfw-prov-del]");
      if (delBtn) {
        disableDuring(delBtn, deleteCustomProvider(delBtn.getAttribute("data-cfw-prov-del")));
      }
    };
    if ($("customizeProvidersList")) {
      $("customizeProvidersList").addEventListener("click", handleCustomizeProviderListClick);
    }
    if ($("settingsOverviewProvidersList")) {
      $("settingsOverviewProvidersList").addEventListener("click", handleCustomizeProviderListClick);
    }

    // "+ Add Provider" form (synced 2-way between Customize FW & Settings)
    function wireAddProviderForm(toggleBtnId, cancelBtnId, formId, pfx) {
      const toggleBtn = $(toggleBtnId);
      const cancelBtn = $(cancelBtnId);
      const form = $(formId);
      if (!form) return;
      if (toggleBtn) {
        toggleBtn.addEventListener("click", () => {
          const open = form.classList.toggle("is-open");
          if (open && $(pfx + "Name")) $(pfx + "Name").focus();
        });
      }
      if (cancelBtn) {
        cancelBtn.addEventListener("click", () => {
          form.classList.remove("is-open");
          form.reset();
        });
      }
      const RAW_SECRET_RE = /^(sk-[A-Za-z0-9_-]{12,}|ghp_[A-Za-z0-9]{12,}|gho_[A-Za-z0-9]{12,}|AIza[0-9A-Za-z_-]{16,}|xoxb-[A-Za-z0-9-]{12,}|Bearer\s+\S+)/i;
      const inferCustomKind = (cat, nm, url) => {
        const probe = (nm + " " + url).toLowerCase();
        if (!url || cat === "Harness") return "custom_cli";
        if (/ollama|:11434/.test(probe)) return "ollama";
        if (/llama\.?cpp|:8080/.test(probe)) return "llamacpp";
        if (/openrouter/.test(probe)) return "openrouter";
        if (/groq/.test(probe)) return "groq";
        if (/deepseek/.test(probe)) return "deepseek";
        if (/anthropic/.test(probe)) return "anthropic_compatible";
        return "openai_compatible";
      };
      form.addEventListener("submit", (e) => {
        e.preventDefault();
        form.__fwSubmitAborted = false;
        const name = ($(pfx + "Name")?.value || "").trim().slice(0, 40);
        if (!name) return;
        const category = $(pfx + "Type")?.value || "Cloud";
        const color = $(pfx + "Color")?.value || "ok";
        const hosts = ($(pfx + "Hosts")?.value || "").trim().slice(0, 200);
        const rawApiKey = ($(pfx + "ApiKey")?.value || "").trim().slice(0, 160);
        const envCandidate = rawApiKey.replace(/^ENV:\s*/i, "").trim();
        if (envCandidate) {
          if (RAW_SECRET_RE.test(rawApiKey) || RAW_SECRET_RE.test(envCandidate)) {
            form.__fwSubmitAborted = true;
            showToast("Use an env var name (ORBIS_CUSTOM_PROVIDER_KEY_* or FW_CUSTOM_KEY_*) — raw API keys are never saved");
            return;
          }
          if (!(envCandidate.length <= 128 && /^(?:ORBIS_CUSTOM_PROVIDER_KEY_|FW_CUSTOM_KEY_)[A-Z0-9_]+$/.test(envCandidate))) {
            form.__fwSubmitAborted = true;
            showToast("API Key env var must start with ORBIS_CUSTOM_PROVIDER_KEY_ or FW_CUSTOM_KEY_ (e.g. ORBIS_CUSTOM_PROVIDER_KEY_DEEPSEEK)");
            return;
          }
        }
        const defaultModel = ($(pfx + "Model")?.value || "").trim().slice(0, 80);
        const slotsRaw = parseInt($(pfx + "Slots")?.value, 10);
        const maxSlots = Number.isFinite(slotsRaw) ? Math.max(1, Math.min(32, slotsRaw)) : 1;
        const short = ($(pfx + "Short")?.value || "").trim().slice(0, 28) || (category === "Local" ? "Local GPU" : category === "Compute" ? "Remote Compute" : category ===
          "Harness" ? "Agent Harness" : "Rolling cap");
        // One typed reading for the entry's own window. Blank means unknown, 0 means 0.
        const pctRaw = parseInt($(pfx + "Pct")?.value, 10);
        const pct = Number.isFinite(pctRaw) ? Math.max(0, Math.min(100, pctRaw)) : null;
        const remaining = ($(pfx + "Remaining")?.value || "").trim().slice(0, 36) || PROVIDER_STATUS_UNKNOWN;
        const slug = name.toLowerCase().replace(/[^a-z0-9_-]+/g, "-").replace(/^[^a-z0-9]+|-+$/g, "").slice(0, 40) ||
          ("custom-" + Date.now().toString(36) + "-" + Math.random().toString(36).slice(2, 6));
        // Reserve live rows even before the first refresh. Older custom records
        // using these dashboard IDs can still be removed through the daemon.
        if (!validCustomProviderId(slug) || ["ollama", "t3-code", "claude-code", "openai-codex"].includes(slug) ||
            state.providers.some((p) => p && !p.custom && p.id === slug)) {
          form.__fwSubmitAborted = true;
          showToast("That provider ID is reserved. Choose a different name.");
          return;
        }
        const customKind = inferCustomKind(category, name, hosts);
        const entry = {
          id: slug,
          name: name,
          category: category,
          short: short,
          pace: "Auto",
          win5h: pct,
          expected5h: null,
          win7d: null,
          expected7d: null,
          remainingText: remaining,
          simpleNote: category + " source added via Customize FW",
          resetText: remaining,
          color: color,
          proOnly: false,
          custom: true,
          enabledOnOverview: true,
          kind: customKind,
          unsynced: !!customProvidersPath(),
          hosts: hosts || undefined,
          apiKeyEnv: envCandidate || undefined,
          defaultModel: defaultModel || undefined,
          maxSlots: maxSlots
        };
        const existingIdx = state.providers.findIndex((p) => p && p.id === slug && p.custom);
        if (existingIdx >= 0) state.providers[existingIdx] = entry;
        else state.providers.push(entry);
        state.overviewBlocks.providerBlocks = true;
        saveCustomization();
        applyOverviewBlockVisibility();
        renderOverviewStatus();
        renderQuotas();
        renderCustomizeModal();
        const runEvalEl = $(pfx + "RunEvalCb");
        form.__fwLastSubmittedProvider = {
          name,
          slug,
          model: defaultModel || slug,
          runEval: runEvalEl ? !!runEvalEl.checked : true
        };
        syncCustomProvider(entry);
        form.reset();
        form.classList.remove("is-open");
        showToast("Added " + name + " to Overview");
      });
    }
    wireAddProviderForm("addProviderToggleBtn", "cancelAddProviderBtn", "addProviderForm", "addProv");
    wireAddProviderForm("settingsAddProviderToggleBtn", "settingsCancelAddProviderBtn", "settingsAddProviderForm", "settingsAddProv");

    // Quick jump & live command chips (synced between Customize FW & Settings)
    function wireQuickJumpAndCmd(containerId, closeFn) {
      const container = $(containerId);
      if (!container) return;
      container.querySelectorAll("[data-cfw-jump]").forEach((btn) => {
        btn.addEventListener("click", () => {
          const dest = btn.getAttribute("data-cfw-jump");
          closeFn();
          if (dest === "limits") {
            openUsageLimits();
          } else if (dest.startsWith("fleet:")) {
            switchTab("fleet");
            if (state.mode !== "pro") applyMode("pro");
            switchFleetSub(dest.split(":")[1]);
          } else {
            switchTab(dest);
          }
        });
      });
      container.querySelectorAll("[data-cfw-cmd]").forEach((btn) => {
        btn.addEventListener("click", () => {
          const cmd = btn.getAttribute("data-cfw-cmd");
          closeFn();
          $("composerTextarea").value = cmd;
          submitComposer();
        });
      });
    }
    wireQuickJumpAndCmd("customizeFwBackdrop", closeCustomizeFw);
    wireQuickJumpAndCmd("settingsQuickJumpGroup", closeSettings);

    $("resetCustomizeFwBtn")?.addEventListener("click", resetCustomizationToDefaults);
    if ($("settingsResetCustomizeBtn")) {
      $("settingsResetCustomizeBtn").addEventListener("click", resetCustomizationToDefaults);
    }

    // Quotas reset
    $("resetAllPaceBtn").addEventListener("click", () => {
      state.providers.forEach((p) => { p.pace = "Auto"; });
      renderQuotas();
      renderOverviewStatus();
      showToast("All provider pace modes reset to Auto");
    });

    // Pipeline refresh queue (live)
    $("runGateBtn")?.addEventListener("click", () => {
      fetchLive(true);
    });

    // Safety switches reflect live hooks-config.json / hooks-guard-config.json and toggle via POST /v1/hook-modules/toggle
    document.querySelectorAll("[data-safety-key]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const sKey = btn.getAttribute("data-safety-key");
        const hookKey = SAFETY_TO_HOOK_KEY[sKey];
        if (!hookKey) return;
        const nextEnabled = btn.getAttribute("aria-checked") !== "true";
        toggleLiveHook(hookKey, nextEnabled, btn);
      });
    });

    const granularHooksHost = $("safetyGranularHooksList");
    if (granularHooksHost) {
      granularHooksHost.addEventListener("click", (ev) => {
        const retry = ev.target.closest?.("[data-guard-retry]");
        const btn = retry ? retry.closest(".pro-hook-row")?.querySelector("[data-hook-key]") : ev.target.closest?.("[data-hook-key]");
        if (!btn) return;
        const hookKey = btn.getAttribute("data-hook-key");
        if (!hookKey) return;
        const nextEnabled = retry ? guardSaveErrors.get(hookKey)?.nextEnabled : btn.getAttribute("aria-checked") !== "true";
        if (typeof nextEnabled === "boolean") toggleLiveHook(hookKey, nextEnabled, btn);
      });
    }

    $("simBlockBtn").addEventListener("click", () => {
      fetchLive(true);
    });

    $("simpleRagToggle").addEventListener("click", () => {
      state.ragEnabled = !state.ragEnabled;
      $("simpleRagToggle").setAttribute("aria-checked", String(state.ragEnabled));
      renderUnderTheHoodCard();
      showToast(state.ragEnabled ? "Project memory enabled" : "Project memory paused");
    });

    // Under the Hood zero-opinion preset button
    $("underTheHoodBtn").addEventListener("click", () => {
      const stats = getOptionalModuleStats();
      applyUnderTheHood(stats.active > 0);
    });

    // Settings Sheet
    let settingsSwipeCloseTimer = null;
    function resetSettingsSheetTransform() {
      if (settingsSwipeCloseTimer) {
        window.clearTimeout(settingsSwipeCloseTimer);
        settingsSwipeCloseTimer = null;
      }
      const sheet = $("settingsSheet") || document.querySelector("#settingsBackdrop .settings-sheet");
      if (sheet) {
        sheet.style.transform = "";
        sheet.style.transition = "";
      }
    }
    const SETTINGS_PAGES = ["general", "appearance", "providers", "orbit", "engine", "about"];
    function switchSettingsPage(pageId) {
      const target = SETTINGS_PAGES.indexOf(pageId) !== -1 ? pageId : "general";
      // Orbit and About remain valid saved destinations within their parent tabs.
      const group = page => page === "orbit" ? "appearance" : page === "about" ? "engine" : page;
      state.settingsPage = target;
      document.querySelectorAll("#settingsPageTabs [data-settings-page]").forEach((btn) => {
        const isAct = btn.getAttribute("data-settings-page") === group(target);
        btn.classList.toggle("is-active", isAct);
        btn.setAttribute("aria-selected", String(isAct));
      });
      document.querySelectorAll("#settingsSheetBody [data-settings-page-panel]").forEach((panel) => {
        panel.classList.toggle("is-active", group(panel.getAttribute("data-settings-page-panel")) === group(target));
      });
      const body = $("settingsSheetBody");
      if (body) body.scrollTop = 0;
      if (target !== group(target)) document.defaultView?.requestAnimationFrame?.(() => {
        if (state.settingsPage === target) $(target === "orbit" ? "settingsPageOrbit" : "settingsPageAbout")?.scrollIntoView?.({ block: "start" });
      });
    }

    let settingsOpenId = 0;
    function openSettings(targetPage) {
      const openId = ++settingsOpenId;
      resetSettingsSheetTransform();
      if (typeof targetPage === "string" && SETTINGS_PAGES.indexOf(targetPage) !== -1) {
        switchSettingsPage(targetPage);
      } else {
        switchSettingsPage(state.settingsPage || "general");
      }
      openExclusiveDrawer($("settingsBackdrop"), closeSettings);
      $("closeSettingsBtn").focus({ preventScroll: true });
      fwAfterPaint(() => {
        if (openId !== settingsOpenId || !$("settingsBackdrop").classList.contains("is-open")) return;
        renderCustomizeModal();
        renderCoreConnect();
        renderCompanionWidget();
        if (typeof hydrateSafetyGuardrailsFromDaemon === "function") void hydrateSafetyGuardrailsFromDaemon();
      });
    }
    let orbitSettingsHighlightTimer = null;
    function openOrbitSettings(e) {
      if (e) e.stopPropagation();
      openSettings("orbit");
      const targets = [
        $("settingsOrbitThreadsRow"),
        $("settingsMuteOfflineOrbitRow"),
        $("settingsOrbitRingOrderGroup")
      ].filter(Boolean);
      if (orbitSettingsHighlightTimer) {
        window.clearTimeout(orbitSettingsHighlightTimer);
        orbitSettingsHighlightTimer = null;
      }
      targets.forEach((el) => el.classList.remove("is-orbit-highlight"));
      window.requestAnimationFrame(() => {
        targets.forEach((el) => el.classList.add("is-orbit-highlight"));
        orbitSettingsHighlightTimer = window.setTimeout(() => {
          targets.forEach((el) => el.classList.remove("is-orbit-highlight"));
          orbitSettingsHighlightTimer = null;
        }, 1800);
      });
    }
    function closeSettings() {
      resetSettingsSheetTransform();
      $("settingsBackdrop").classList.remove("is-open");
      const addForm = $("settingsAddProviderForm");
      if (addForm) addForm.classList.remove("is-open");
    }

