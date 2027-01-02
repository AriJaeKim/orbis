    delBtn.addEventListener("click", (e) => {
      e.stopPropagation();
      const open = !delMenu.classList.contains("is-open");
      if (open) closeTransientMenus();
      delMenu.classList.toggle("is-open", open);
      delBtn.setAttribute("aria-expanded", String(open));
      if (open) {
        clampPopoverToViewport(delMenu);
      }
    });
    window.addEventListener("resize", () => {
      if (delMenu.classList.contains("is-open")) {
        clampPopoverToViewport(delMenu);
      }
    });
    document.addEventListener("click", (e) => {
      if (!delMenu.contains(e.target) && e.target !== delBtn) {
        closeComposerDelegateMenu();
      }
    });

    // Singular Provider + Effort target pill & popover (Device, Provider, Model, Effort, Access)
    const targetBtn = $("composerTargetPill");
    const targetMenu = $("composerTargetMenu");
    const targetDone = $("composerTargetDone");
    function anchorTargetMenu(){
      if(!targetMenu.classList.contains("is-open"))return;
      const r=targetBtn.getBoundingClientRect();
      const header=Math.max(0,document.querySelector(".app-header")?.getBoundingClientRect().bottom||0);
      const minTop=header+12;
      const css=(key,val)=>targetMenu.style.setProperty(key,val,"important");
      css("position","fixed");css("transform","none");css("margin","0");css("bottom","auto");css("right","auto");
      css("width","min(320px, calc(100vw - 24px))");css("z-index","2147483600");
      css("overflow-y","auto");css("max-height","none");
      const h=targetMenu.offsetHeight,w=targetMenu.offsetWidth;
      const up=r.top-header>=h+20;
      const y=up?r.top-h-8:Math.max(minTop,Math.min(r.bottom+8,innerHeight-92));
      css("max-height",Math.max(40,innerHeight-y-12)+"px");
      css("top",y+"px");css("left",Math.max(12,Math.min(r.left,innerWidth-w-12))+"px");
    }
    document.addEventListener("scroll",anchorTargetMenu,true);
    window.visualViewport?.addEventListener("resize",anchorTargetMenu);
    window.addEventListener("fw-ui-scale-change",anchorTargetMenu);
    const TARGET_PROVIDER_META = {
      Auto: { color: "#60a5fa", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><path d="M8 1.8 9.6 6.4 14.2 8 9.6 9.6 8 14.2 6.4 9.6 1.8 8 6.4 6.4 8 1.8Z" ' +
          'stroke="currentColor" stroke-width="1.4" stroke-linejoin="round"/></svg>' },
      Claude: { color: "#f59e0b", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="8" r="2.2" fill="currentColor"/><path d="M8 1.5v3M8 ' +
          '11.5v3M1.5 8h3M11.5 8h3M3.4 3.4l2.1 2.1M10.5 10.5l2.1 2.1M12.6 3.4l-2.1 2.1M5.5 10.5l-2.1 2.1" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/></svg>' },
      Codex: { color: "#34d399", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><polygon points="8,1.8 13.4,4.9 13.4,11.1 8,14.2 2.6,11.1 2.6,4.9" ' +
          'stroke="currentColor" stroke-width="1.35" stroke-linejoin="round"/><circle cx="8" cy="8" r="1.8" fill="currentColor"/></svg>' },
      "Codex API Key": { color: "#10b981", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><polygon points="8,1.8 13.4,4.9 13.4,11.1 8,14.2 2.6,11.1 2.6,4.9" ' +
          'stroke="currentColor" stroke-width="1.35" stroke-linejoin="round"/><circle cx="8" cy="8" r="1.8" fill="currentColor"/></svg>' },
      Antigravity: { color: "#a78bfa", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><path d="M8 2.2 13.2 13H2.8L8 2.2Z" stroke="currentColor" stroke-width="1.35" ' +
          'stroke-linejoin="round"/><circle cx="8" cy="9.6" r="1.3" fill="currentColor"/></svg>' },
      "Bonsai (Local)": { color: "#4ade80", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><path d="M8 13.5V7.5M8 7.5C8 4.8 10.2 3 13 3c0 2.8-1.8 4.5-5 4.5ZM8 9.2C8 6.8 ' +
          '5.8 5.2 3 5.2c0 2.4 1.8 4 5 4Z" stroke="currentColor" stroke-width="1.3" stroke-linecap="round" stroke-linejoin="round"/></svg>' },
      Local: { color: "#f59e0b", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><rect x="3" y="3" width="10" height="10" rx="2.5" stroke="currentColor" ' +
          'stroke-width="1.35"/><circle cx="8" cy="8" r="2" fill="currentColor"/></svg>' },
      Colab: { color: "#fb923c", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><circle cx="6.2" cy="8" r="3.4" stroke="currentColor" stroke-width="1.35"/>' +
          '<circle cx="10.2" cy="8" r="3.4" stroke="currentColor" stroke-width="1.35"/></svg>' },
      OpenCode: { color: "#38bdf8", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><path d="M5.5 4.5 2 8l3.5 3.5M10.5 4.5 14 8l-3.5 3.5" stroke="currentColor" ' +
          'stroke-width="1.4" stroke-linecap="round" stroke-linejoin="round"/></svg>' },
      Kiro: { color: "#c084fc", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><rect x="3" y="3" width="10" height="10" rx="2.5" stroke="currentColor" ' +
          'stroke-width="1.35"/><circle cx="6.2" cy="7.5" r="1" fill="currentColor"/><circle cx="9.8" cy="7.5" r="1" fill="currentColor"/></svg>' },
      Ollama: { color: "#e2e8f0", svg:
        '<svg width="13" height="13" viewBox="0 0 16 16" fill="none"><circle cx="8" cy="8.5" r="4.8" stroke="currentColor" stroke-width="1.35"/><path ' +
          'd="M5.5 4.4V2.2M10.5 4.4V2.2" stroke="currentColor" stroke-width="1.35" stroke-linecap="round"/></svg>' }
    };
    function syncComposerTargetPill() {
      const iconEl = $("composerTargetIcon");
      const labelEl = $("composerTargetLabel");
      const effEl = $("composerTargetEffort");
      if (!iconEl || !labelEl || !effEl) return;
      const fam = $("composerFamily")?.value || "Auto";
      const mod = ($("composerModel")?.value || "Auto").replace(/^Model:\s*/i, "");
      const eff = ($("composerEffort")?.value || "Auto").replace(/^Effort:\s*/i, "");
      const env = ($("composerEnv")?.value || "").replace(/^●\s*/, "").replace(/\s*\(Local\)$/, "");
      const acc = $("composerAccess")?.value || "Default";
      const meta = TARGET_PROVIDER_META[fam] || TARGET_PROVIDER_META.Auto;
      iconEl.innerHTML = meta.svg;
      iconEl.style.color = meta.color;
      labelEl.textContent = fam === "Auto"
        ? "Auto"
        : (mod && mod !== "Auto"
          ? (typeof window.fwModelDisplayLabel === "function" ? window.fwModelDisplayLabel(fam, mod) : (MODEL_DISPLAY_LABELS[mod] || mod))
          : (fam === "Antigravity" ? "Gemini" : fam));
      effEl.textContent = eff === "Medium" ? "Med" : (eff === "Ultrathink" ? "UltraT" : eff);
      targetBtn?.setAttribute("title", [env || "Local", fam, mod, "Effort: " + eff, "Access: " + acc].join(" · "));
    }
    window.__syncComposerTargetPill = syncComposerTargetPill;
    if (targetBtn && targetMenu) {
      targetBtn.addEventListener("click", (e) => {
        e.stopPropagation();
        if (typeof window.fwOpenModelSheet === "function") {
          closeTransientMenus();
          window.fwOpenModelSheet();
          return;
        }
        const open = !targetMenu.classList.contains("is-open");
        if (open) closeTransientMenus();
        targetMenu.classList.toggle("is-open", open);
        targetBtn.setAttribute("aria-expanded", String(open));
        if(open){document.body.append(targetMenu);anchorTargetMenu();}
      });
      targetDone?.addEventListener("click", (e) => {
        e.stopPropagation();
        closeComposerTargetMenu();
      });
      window.addEventListener("resize", () => {
        anchorTargetMenu();
      });
      document.addEventListener("click", (e) => {
        if (!targetMenu.contains(e.target) && !targetBtn.contains(e.target)) {
          closeComposerTargetMenu();
        }
      });
      document.addEventListener("keydown", (e) => {
        if (dismissOnEscape(e, targetMenu)) {
          closeComposerTargetMenu();
          targetBtn.focus();
        }
      });
      ["composerEnv", "composerFamily", "composerModel", "composerEffort", "composerAccess"].forEach((id) => {
        $(id)?.addEventListener("change", syncComposerTargetPill);
      });
      syncComposerTargetPill();
    }

    // These legacy badges start with .ok in the HTML. Only restore their
    // positive styling when the renderer has supplied a known reading.
    for (const id of ["simpleFleetQueueTag", "timelineQuotaSummaryPill", "pipelineGateTag"]) {
      const tag = $(id);
      if (!tag) continue;
      const syncReading = () => {
        const value = tag.textContent.trim();
        tag.toggleAttribute("data-fw-measured", !!value && !/loading|unknown|unavailable|—/i.test(value));
      };
      syncReading();
      new MutationObserver(syncReading).observe(tag, { childList: true, characterData: true, subtree: true });
    }

    // Switchable Design Themes (gallery | instrument | glass | material)
    const DESIGN_THEMES = ["gallery", "instrument", "glass", "material"];
    const DESIGN_THEME_BADGES = { gallery: "Gallery", instrument: "Instrument", glass: "Glass", material: "Material 3" };
    function applyDesignTheme(name, persist) {
      const th = DESIGN_THEMES.includes(name) ? name : "glass";
      if (document.documentElement.getAttribute("data-design-theme") !== th) {
        document.documentElement.setAttribute("data-design-theme", th);
      }
      document.documentElement.setAttribute("data-interface-style", th);
      document.querySelectorAll("[data-design-theme-pick]").forEach((b) => {
        const active = b.getAttribute("data-design-theme-pick") === th;
        b.setAttribute("aria-pressed", String(active));
        b.classList.toggle("is-active", active);
      });
      const badge = $("settingsDesignThemeBadge");
      if (badge) badge.textContent = DESIGN_THEME_BADGES[th];
      if (persist) {
        try { localStorage.setItem("fw.designTheme", th); } catch (_) {}
      }
    }
    window.__fwApplyDesignTheme = applyDesignTheme;
    let savedDesignTheme = "glass";
    try { savedDesignTheme = localStorage.getItem("fw.designTheme") || "glass"; } catch (_) {}
    applyDesignTheme(savedDesignTheme, false);
    document.querySelectorAll("[data-design-theme-pick]").forEach((btn) => {
      btn.addEventListener("click", (e) => {
        e.stopPropagation();
        const next = btn.getAttribute("data-design-theme-pick");
        applyDesignTheme(next, true);
        const names = { gallery: "Gallery Monochrome", instrument: "Precision Instrument", material: "Material 3 Expressive" };
        showToast("Theme: " + (names[next] || "Calm Frosted Glass"));
      });
    });
    document.addEventListener("keydown", (e) => {
      if (dismissOnEscape(e, delMenu)) {
        closeComposerDelegateMenu();
        delBtn.focus();
      }
    });

    // Auto Task Delegation controls (Settings + Pro Composer + Pro Fleet)
    $("settingsAlwaysDelegate").addEventListener("click", () => {
      persistDelegationToDaemon({ always_delegate: !state.delegation.always });
    });
    bindDelegateLaunch();
    $("settingsAutoDelegateToggle").addEventListener("click", () => {
      setDelegationEnabled(!(state.delegation.enabled && state.delegation.mode !== "off"));
    });
    $("composerDelegateMasterToggle").addEventListener("click", () => {
      setDelegationEnabled(!(state.delegation.enabled && state.delegation.mode !== "off"));
    });
    document.querySelectorAll("[data-del-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        setDelegationMode(btn.getAttribute("data-del-mode"));
        closeComposerDelegateMenu();
      });
    });
    document.querySelectorAll("[data-del-streams]").forEach((btn) => {
      btn.addEventListener("click", () => {
        setDelegationStreams(btn.getAttribute("data-del-streams"));
      });
    });
    [$("settingsStreamsInput"), $("composerStreamsInput"), $("orchDelegateStreams")].forEach((inp) => {
      if (!inp) return;
      inp.addEventListener("change", () => {
        if (!inp.reportValidity()) return;
        setDelegationStreams(inp.value, inp.id === "orchDelegateStreams");
      });
    });
    document.querySelectorAll("[data-del-agents]").forEach((btn) => {
      btn.addEventListener("click", () => {
        setDelegationAgentCount(btn.getAttribute("data-del-agents"));
      });
    });
    [$("settingsAgentCountInput"), $("composerAgentCountInput")].forEach((inp) => {
      if (!inp) return;
      inp.addEventListener("change", (e) => {
        const v = String(e.target.value || "").trim();
        setDelegationAgentCount(v ? v : "auto");
      });
    });

    // (4) Under the Hood Hooks toggle & Core shortcut
    if ($("uthHooksToggle")) {
      $("uthHooksToggle").addEventListener("click", () => {
        setHooksEnabled(!state.hooksEnabled);
      });
    }

    // Pass #6: Settings / Under the Hood Pro Operator Envelope wiring
    if (typeof ensureSafetyTogglesHub === "function") {
      ensureSafetyTogglesHub().subscribe((snap, source) => {
        if (source === "dashboard_save" || !snap || !snap.safety_guardrails) return;
        applyCanonicalSafetyGuardrails(snap.safety_guardrails);
      });
    }
    if (typeof window !== "undefined" && window) {
      window.__fwProEnvOpenPrCap = { hydrate: hydrateOpenPrCapFromDaemon, persist: persistOpenPrCapToDaemon, parse: parseDaemonPrCap };
      window.__fwSafetyGuardrailsSettings = { hydrate: hydrateSafetyGuardrailsFromDaemon, persist: persistSafetyGuardrailsToDaemon, setMaster: setHooksEnabled };
    }
    if ($("settingsGranularHooksList")) {
      $("settingsGranularHooksList").addEventListener("click", (e) => {
        const btn = e.target.closest("[data-env-hook]");
        if (!btn) return;
        const key = btn.getAttribute("data-env-hook");
        const prevHooks = Object.assign({}, state.proEnv.hooks);
        const prevEnabled = !!state.hooksEnabled;
        const nextVal = !(state.proEnv.hooks[key] !== false);
        state.proEnv.hooks[key] = nextVal;
        state.hooksEnabled = countActiveProHooks(state.proEnv.hooks) > 0;
        if (state.hooksEnabled) _lastActiveHooksSnapshot = Object.assign({}, state.proEnv.hooks);
        savePass3State();
        saveProEnv();
        renderHooksControl();
        void persistSafetyGuardrailsToDaemon({ [key]: nextVal }, prevHooks, prevEnabled);
      });
    }
    if ($("settingsComputeFleetGrid")) {
      $("settingsComputeFleetGrid").addEventListener("click", (e) => {
        const btn = e.target.closest("[data-env-compute]");
        if (!btn) return;
        const key = btn.getAttribute("data-env-compute");
        state.proEnv.computeFleet[key] = !state.proEnv.computeFleet[key];
        saveProEnv();
        renderProEnvSettings();
      });
    }
    let _proEnvPolicyCache = null;
    async function hydrateProEnvFromDaemon() {
      try {
        const r = await fetch("/v1/delegation/balance", { cache: "no-store", credentials: "same-origin" });
        if (!r.ok) return;
        const data = await r.json();
        if (data && data.policy) {
          _proEnvPolicyCache = data.policy;
          if (Number.isFinite(data.policy.max_ram_pct)) state.proEnv.gates.ramGatePct = Math.round(data.policy.max_ram_pct);
          if (Number.isFinite(data.policy.max_cpu_pct)) state.proEnv.gates.cpuGatePct = Math.round(data.policy.max_cpu_pct);
          if (Number.isFinite(data.policy.max_heavy_jobs)) state.proEnv.gates.maxHeavyJobs = Math.round(data.policy.max_heavy_jobs);
          saveProEnv();
          renderProEnvSettings();
        }
        if (Array.isArray(data?.nodes) && $("settingsProEnvSummaryTag")) {
          const online = data.nodes.filter(n => n.reachable).length;
          const effHeavy = Number.isFinite(data?.effective_max_heavy_jobs) ? data.effective_max_heavy_jobs : null;
          const heavyPart = effHeavy !== null ? (" · Heavy ≤" + effHeavy + " (base " + state.proEnv.gates.maxHeavyJobs + ")") : "";
          $("settingsProEnvSummaryTag").textContent = online + "/" + data.nodes.length + " nodes · RAM " + state.proEnv.gates.ramGatePct + "%" + heavyPart;
        }
      } catch (_) {}
    }
    async function persistProEnvPolicyToDaemon() {
      try {
        const patch = {
          max_ram_pct: Number(state.proEnv.gates.ramGatePct) || 90,
          max_cpu_pct: state.proEnv.gates.cpuGatePct === "off" ? 100 : (Number(state.proEnv.gates.cpuGatePct) || 85),
          max_heavy_jobs: Number(state.proEnv.gates.maxHeavyJobs) || 2
        };
        const r = await fetch("/v1/delegation/balance/policy", {
          method: "PUT",
          credentials: "same-origin",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(patch)
        });
        if (r.ok) {
          const data = await r.json().catch(() => null);
          if (data && data.policy) _proEnvPolicyCache = data.policy;
        } else {
          showToast("Pro envelope policy save failed (HTTP " + r.status + ")");
        }
      } catch (err) {
        showToast("Pro envelope policy save failed: " + (err?.message || "network error"));
      }
    }
    hydrateProEnvFromDaemon();
    void hydrateOpenPrCapFromDaemon();
    void hydrateSafetyGuardrailsFromDaemon();
    const syncSettingsGateToOb = (key, val) => {
      const prevVal = state.proEnv.gates[key];
      state.proEnv.gates[key] = val;
      saveProEnv();
      if (typeof onboardingDraft === "object" && onboardingDraft && onboardingDraft.proEnv && onboardingDraft.proEnv.gates) {
        onboardingDraft.proEnv.gates[key] = val;
        if ($("onboardingOverlay") && $("onboardingOverlay").classList.contains("is-open")) {
          renderOnboardingModal();
        }
      }
      renderProEnvSettings();
      if (key === "ramGatePct" || key === "cpuGatePct" || key === "maxHeavyJobs") {
        persistProEnvPolicyToDaemon();
      } else if (key === "openPrCap" && typeof persistOpenPrCapToDaemon === "function") {
        void persistOpenPrCapToDaemon(val, prevVal);
      }
    };
    if ($("settingsRamGateInput")) {
      $("settingsRamGateInput").addEventListener("change", (e) => {
        syncSettingsGateToOb("ramGatePct", normalizeRamGate(e.target.value));
      });
    }
    document.querySelectorAll("[data-env-ram]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncSettingsGateToOb("ramGatePct", normalizeRamGate(btn.getAttribute("data-env-ram")));
      });
    });
    if ($("settingsCpuGateInput")) {
      $("settingsCpuGateInput").addEventListener("change", (e) => {
        syncSettingsGateToOb("cpuGatePct", normalizeCpuGate(e.target.value));
      });
    }
    document.querySelectorAll("[data-env-cpu]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncSettingsGateToOb("cpuGatePct", normalizeCpuGate(btn.getAttribute("data-env-cpu")));
      });
    });
    if ($("settingsHeavyJobsInput")) {
      $("settingsHeavyJobsInput").addEventListener("change", (e) => {
        syncSettingsGateToOb("maxHeavyJobs", normalizeHeavyJobs(e.target.value));
      });
    }
    document.querySelectorAll("[data-env-jobs]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncSettingsGateToOb("maxHeavyJobs", normalizeHeavyJobs(btn.getAttribute("data-env-jobs")));
      });
    });
    if ($("settingsPrCapInput")) {
      $("settingsPrCapInput").addEventListener("change", (e) => {
        if (typeof parseDaemonPrCap === "function") {
          const parsed = parseDaemonPrCap(e.target.value);
          if (!parsed.ok) {
            renderProEnvSettings();
            showToast(parsed.error);
            return;
          }
          syncSettingsGateToOb("openPrCap", parsed.value);
          return;
        }
        syncSettingsGateToOb("openPrCap", normalizePrCap(e.target.value));
      });
    }
    document.querySelectorAll("[data-env-prcap]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncSettingsGateToOb("openPrCap", normalizePrCap(btn.getAttribute("data-env-prcap")));
      });
    });
    if ($("settingsDiskGateInput")) {
      $("settingsDiskGateInput").addEventListener("change", (e) => {
        syncSettingsGateToOb("diskFreeGateGb", normalizeDiskFreeGate(e.target.value || "auto"));
      });
    }
    document.querySelectorAll("[data-env-disk]").forEach((btn) => {
      btn.addEventListener("click", () => {
        syncSettingsGateToOb("diskFreeGateGb", normalizeDiskFreeGate(btn.getAttribute("data-env-disk")));
      });
    });
    if ($("settingsTailscaleToggle")) {
      $("settingsTailscaleToggle").addEventListener("click", () => {
        state.proEnv.tailscale.enabled = !state.proEnv.tailscale.enabled;
        saveProEnv();
        renderProEnvSettings();
      });
    }
    if ($("settingsTailscaleHostsInput")) {
      $("settingsTailscaleHostsInput").addEventListener("input", (e) => {
        window.fwEngineEnv.hostEdited = true;
        state.proEnv.tailscale.hosts = cleanTailnetHosts(e.target.value);
        state.proEnv.tailscale.hostsCleared = !state.proEnv.tailscale.hosts;
        saveProEnv();
      });
    }
    if ($("settingsPhoneBridgeToggle")) {
      $("settingsPhoneBridgeToggle").addEventListener("click", () => {
        state.proEnv.tailscale.phoneHttpsBridge = !state.proEnv.tailscale.phoneHttpsBridge;
        saveProEnv();
        renderProEnvSettings();
      });
    }
    if ($("uthOpenCoreBtn")) {
      $("uthOpenCoreBtn").addEventListener("click", () => {
        if (typeof switchSettingsPage === "function") switchSettingsPage("engine");
        const fold = $("settingsCoreFold");
        if (fold) fold.open = true;
        const grp = $("settingsCoreGroup");
        if (grp && grp.scrollIntoView) {
          window.requestAnimationFrame(() => grp.scrollIntoView({ behavior: "smooth", block: "start" }));
        }
      });
    }

    // (8) Install / Connect Your Own Core controls (synced 2-way between Customize FW & Settings)
    document.querySelectorAll("[data-core-mode]").forEach((btn) => {
      btn.addEventListener("click", () => {
        setCoreMode(btn.getAttribute("data-core-mode"));
      });
    });
    if ($("verifyCustomCoreBtn")) {
      $("verifyCustomCoreBtn").addEventListener("click", () => verifyCustomCoreEndpoint("customCoreEndpoint"));
    }
    if ($("settingsVerifyCustomCoreBtn")) {
      $("settingsVerifyCustomCoreBtn").addEventListener("click", () => verifyCustomCoreEndpoint("settingsCustomCoreEndpoint"));
    }
    if ($("customCoreEndpoint")) {
      $("customCoreEndpoint").addEventListener("input", (e) => {
        if ($("settingsCustomCoreEndpoint")) $("settingsCustomCoreEndpoint").value = e.target.value;
      });
      $("customCoreEndpoint").addEventListener("keydown", (e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          verifyCustomCoreEndpoint("customCoreEndpoint");
        }
      });
    }
    if ($("settingsCustomCoreEndpoint")) {
      $("settingsCustomCoreEndpoint").addEventListener("input", (e) => {
        if ($("customCoreEndpoint")) $("customCoreEndpoint").value = e.target.value;
      });
      $("settingsCustomCoreEndpoint").addEventListener("keydown", (e) => {
        if (e.key === "Enter") {
          e.preventDefault();
          verifyCustomCoreEndpoint("settingsCustomCoreEndpoint");
        }
      });
    }
    function copyCoreText(elId, label) {
      const el = $(elId);
      if (!el) return;
      const txt = el.textContent.trim();
      if (navigator.clipboard && navigator.clipboard.writeText) {
        navigator.clipboard.writeText(txt).then(() => showToast("Copied " + label)).catch(() => showToast("Command: " + txt));
      } else {
        showToast("Command: " + txt);
      }
    }
    if ($("copyCoreInstallBtn")) {
      $("copyCoreInstallBtn").addEventListener("click", () => copyCoreText("coreInstallCmd", "install command"));
    }
    if ($("copyCoreBridgeBtn")) {
      $("copyCoreBridgeBtn").addEventListener("click", () => copyCoreText("coreBridgeCmd", "bridge command"));
    }
    if ($("settingsCopyCoreInstallBtn")) {
      $("settingsCopyCoreInstallBtn").addEventListener("click", () => copyCoreText("settingsCoreInstallCmd", "install command"));
    }
    if ($("settingsCopyCoreBridgeBtn")) {
      $("settingsCopyCoreBridgeBtn").addEventListener("click", () => copyCoreText("settingsCoreBridgeCmd", "bridge command"));
    }
