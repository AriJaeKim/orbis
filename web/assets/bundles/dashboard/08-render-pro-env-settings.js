  function renderProEnvSettings(preserveDisk = false) {
    const env = state.proEnv;
    if (!env) return;

    const hookCount = countActiveProHooks(env.hooks);
    const fleetCount = countActiveComputeFleet(env.computeFleet);
    const masterHooksOn = !!state.hooksEnabled;

    if ($("uthGranularHooksTag")) {
      $("uthGranularHooksTag").textContent = masterHooksOn ? (hookCount + "/5 local selections") : "Local preferences off";
      $("uthGranularHooksTag").className = "tag mono " + (masterHooksOn && hookCount > 0 ? "ok" : "amber");
    }
    if ($("settingsGranularHooksList")) {
      $("settingsGranularHooksList").innerHTML = buildGranularHooksHtml(env.hooks, masterHooksOn, "data-env-hook");
    }
    if ($("settingsComputeCountTag")) {
      $("settingsComputeCountTag").textContent = fleetCount + "/5 active";
      $("settingsComputeCountTag").className = "tag mono " + (fleetCount > 0 ? "ok" : "amber");
    }
    if ($("settingsComputeFleetGrid")) {
      $("settingsComputeFleetGrid").innerHTML = buildComputeFleetHtml(env.computeFleet, "data-env-compute");
    }

    if ($("settingsRamGateTag")) $("settingsRamGateTag").textContent = env.gates.ramGatePct + "%";
    if ($("settingsRamGateInput") && document.activeElement !== $("settingsRamGateInput")) {
      $("settingsRamGateInput").value = String(env.gates.ramGatePct);
    }
    document.querySelectorAll("[data-env-ram]").forEach((btn) => {
      const active = Number(btn.getAttribute("data-env-ram")) === env.gates.ramGatePct;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("settingsCpuGateTag")) $("settingsCpuGateTag").textContent = formatCpuGateLabel(env.gates.cpuGatePct);
    if ($("settingsCpuGateInput") && document.activeElement !== $("settingsCpuGateInput")) {
      if (env.gates.cpuGatePct === "off") {
        $("settingsCpuGateInput").value = "";
        $("settingsCpuGateInput").placeholder = "Off";
      } else {
        $("settingsCpuGateInput").value = String(env.gates.cpuGatePct);
        $("settingsCpuGateInput").placeholder = "85";
      }
    }
    document.querySelectorAll("[data-env-cpu]").forEach((btn) => {
      const v = btn.getAttribute("data-env-cpu");
      const active = (v === "off" && env.gates.cpuGatePct === "off") || (v !== "off" && Number(v) === env.gates.cpuGatePct);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("settingsHeavyJobsTag")) $("settingsHeavyJobsTag").textContent = formatHeavyJobsLabel(env.gates.maxHeavyJobs);
    if ($("settingsHeavyJobsInput") && document.activeElement !== $("settingsHeavyJobsInput")) {
      if (env.gates.maxHeavyJobs === "auto") {
        $("settingsHeavyJobsInput").value = "";
        $("settingsHeavyJobsInput").placeholder = "Auto";
      } else {
        $("settingsHeavyJobsInput").value = String(env.gates.maxHeavyJobs);
        $("settingsHeavyJobsInput").placeholder = "2";
      }
    }
    document.querySelectorAll("[data-env-jobs]").forEach((btn) => {
      const v = btn.getAttribute("data-env-jobs");
      const active = (v === "auto" && env.gates.maxHeavyJobs === "auto") || (v !== "auto" && Number(v) === env.gates.maxHeavyJobs);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("settingsPrCapTag")) $("settingsPrCapTag").textContent = formatPrCapLabel(env.gates.openPrCap);
    if ($("settingsPrCapInput") && document.activeElement !== $("settingsPrCapInput")) {
      if (env.gates.openPrCap === "unlimited") {
        $("settingsPrCapInput").value = "";
        $("settingsPrCapInput").placeholder = "∞";
      } else {
        $("settingsPrCapInput").value = String(env.gates.openPrCap);
        $("settingsPrCapInput").placeholder = "10";
      }
    }
    document.querySelectorAll("[data-env-prcap]").forEach((btn) => {
      const v = btn.getAttribute("data-env-prcap");
      const active = (v === "unlimited" && env.gates.openPrCap === "unlimited") || (v !== "unlimited" && Number(v) === env.gates.openPrCap);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("settingsDiskGateTag")) $("settingsDiskGateTag").textContent = formatDiskFreeGateLabel(env.gates.diskFreeGateGb);
    if (!preserveDisk && $("settingsDiskGateInput") && document.activeElement !== $("settingsDiskGateInput")) {
      if (env.gates.diskFreeGateGb === "auto") {
        $("settingsDiskGateInput").value = "";
        $("settingsDiskGateInput").placeholder = "Auto";
      } else {
        $("settingsDiskGateInput").value = String(env.gates.diskFreeGateGb);
        $("settingsDiskGateInput").placeholder = "25";
      }
    }
    document.querySelectorAll("[data-env-disk]").forEach((btn) => {
      const v = btn.getAttribute("data-env-disk");
      const active = (v === "auto" && env.gates.diskFreeGateGb === "auto") || (v !== "auto" && Number(v) === env.gates.diskFreeGateGb);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    if ($("settingsGatesSummaryTag")) {
      $("settingsGatesSummaryTag").textContent =
        "RAM " + env.gates.ramGatePct + "% · CPU " + formatCpuGateLabel(env.gates.cpuGatePct) + " · Disk " + formatDiskGateCompact(env.gates.diskFreeGateGb);
    }
    if ($("settingsProEnvSummaryTag")) {
      $("settingsProEnvSummaryTag").textContent = fleetCount + "/5 fleet · RAM " + env.gates.ramGatePct + "%";
    }

    if ($("settingsTailscaleToggle")) {
      $("settingsTailscaleToggle").setAttribute("aria-checked", String(!!env.tailscale.enabled));
    }
    if ($("settingsTailscaleHostsInput") && document.activeElement !== $("settingsTailscaleHostsInput") && !window.fwUx5Engine?.hostDirty()) {
      $("settingsTailscaleHostsInput").value = env.tailscale.hosts || "";
    }
    if ($("settingsPhoneBridgeToggle")) {
      $("settingsPhoneBridgeToggle").setAttribute("aria-checked", String(!!env.tailscale.phoneHttpsBridge));
    }
    if ($("settingsTailscaleSummaryTag")) {
      if (liveTailscaleStatus) {
        renderLiveTailscaleStatus(liveTailscaleStatus);
      } else {
        $("settingsTailscaleSummaryTag").textContent = env.tailscale.enabled
          ? (env.tailscale.phoneHttpsBridge ? "Mesh + Phone ON" : "Mesh ON")
          : "Mesh OFF";
        $("settingsTailscaleSummaryTag").className = "tag mono " + (env.tailscale.enabled ? "ok" : "");
      }
    }
  }

  function validateCoreEndpoint(rawVal) {
    const val = String(rawVal || "").trim();
    if (!val) {
      return { ok: false, msg: "Fail-closed: enter a daemon URL (http/https/ws/wss/unix) or absolute binary path." };
    }
    if (/\s/.test(val)) {
      return { ok: false, msg: "Fail-closed: endpoint/path cannot contain spaces." };
    }
    if (/^(javascript|data|vbscript|file):/i.test(val)) {
      return { ok: false, msg: "Fail-closed: unsupported or unsafe URL scheme." };
    }
    const isUrl = /^(https?|wss?):\/\/[a-zA-Z0-9._-]+(:\d{1,5})?(\/[^\s]*)?$/i.test(val);
    const isUnix = /^unix:\/\/\/[^\s]+$/i.test(val);
    const isAbsPath = /^(\/[a-zA-Z0-9._/@-]+|[A-Za-z]:[\\/][a-zA-Z0-9._/\\-]+)$/.test(val);
    if (!isUrl && !isUnix && !isAbsPath) {
      return { ok: false, msg: "Fail-closed: invalid endpoint. Use e.g. http://127.0.0.1:7842 or /usr/local/bin/fw-core." };
    }
    return { ok: true, value: val };
  }

  function setCoreMode(nextMode, silent) {
    state.coreConfig.mode = nextMode === "custom" ? "custom" : "bundled";
    savePass3State();
    saveLivePrefs();
    renderCoreConnect();
    if (!silent) {
      showToast(state.coreConfig.mode === "bundled"
        ? "Bundled Rust Core (fw-core) selected"
        : "Custom Core mode selected — enter endpoint to verify");
    }
  }

  let coreVerifySeq = 0;
  async function verifyCustomCoreEndpoint(sourceInputId) {
    const inp = $(sourceInputId || "customCoreEndpoint") || $("customCoreEndpoint") || $("settingsCustomCoreEndpoint");
    const statusEls = [$("coreCustomStatus"), $("settingsCoreCustomStatus")].filter(Boolean);
    if (!inp || !statusEls.length) return;
    const rawVal = inp.value;
    [$("customCoreEndpoint"), $("settingsCustomCoreEndpoint")].forEach((el) => {
      if (el && el !== inp) el.value = rawVal;
    });
    const seq = ++coreVerifySeq;
    const check = validateCoreEndpoint(rawVal);
    state.coreConfig.verified = false;
    state.coreConfig.livenessOnly = false;
    state.coreConfig.note = "";
    if (!check.ok) {
      savePass3State();
      saveLivePrefs();
      statusEls.forEach((el) => {
        el.className = "core-status-msg is-error";
        el.textContent = check.msg;
      });
      renderCoreConnect(true);
      showToast("Custom Core validation failed (fail-closed)");
      return;
    }
    state.coreConfig.mode = "custom";
    state.coreConfig.endpoint = check.value;
    let verified = false, livenessOnly = false, note = "";
    const isUrl = /^(https?|wss?):/i.test(check.value);
    if (!isUrl) {
      statusEls.forEach((el) => { el.className = "core-status-msg"; el.textContent = "Asking the daemon to check " + check.value + " …"; });
      try {
        const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
        const res = await fetch(V1_ROUTES.postCoresVerify, { method: "POST", cache: "no-store", headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ endpoint: check.value }), signal: AbortSignal.timeout(4000) });
        const body = res.ok ? await res.json().catch(() => null) : null;
        const checks = body && Array.isArray(body.checks) ? body.checks : [];
        const failed = checks.find((c) => !c || c.ok !== true);
        verified = !!(body && body.ok === true && checks.length && !failed);
        note = verified ? (body.kind === "unix_socket" ? "daemon connected to the socket" : "daemon found an executable file (not launched)")
          : "Unverified: " + (failed ? "daemon check failed: " + String(failed.check || "unknown").replace(/_/g, " ")
            : res.ok ? "unexpected daemon reply" : "daemon returned HTTP " + res.status);
      } catch (_) { note = "Unverified: the daemon could not be reached to check this path."; }
    } else {
      statusEls.forEach((el) => { el.className = "core-status-msg"; el.textContent = "Checking " + check.value + " …"; });
      try {
        const { V1_ROUTES } = await import("/assets/generated/v1-routes.js");
        const origin = check.value.replace(/^ws/i, "http").replace(/\/+$/, "");
        const signal = AbortSignal.timeout(4000);
        // Across origins the daemon exposes only a credential-free liveness response.
        const crossOrigin = new URL(origin).origin !== location.origin;
        const res = await fetch(origin + V1_ROUTES.getHealth, {
          cache: "no-store", signal, mode: "cors", credentials: "omit",
          redirect: "error", referrerPolicy: "no-referrer",
          headers: { Accept: crossOrigin ? "application/vnd.orbis.liveness+json" : "application/json" }
        });
        const body = res.ok ? await res.json().catch(() => null) : null;
        verified = body?.ok === true && body.service === "fw-daemon";
        livenessOnly = crossOrigin && res.status === 200 && body?.ok === true && Object.keys(body).length === 1;
        const problem = res.ok ? "unexpected health response" : "HTTP " + res.status;
        note = livenessOnly ? "Endpoint reachable. Service identity unverified. This page still uses its own daemon."
          : verified ? "" : "Unverified: " + problem;
      } catch (_) {
        note = "Unverified: endpoint unreachable or blocked by the browser (another computer needs https).";
      }
    }
    if (seq !== coreVerifySeq) return;
    state.coreConfig.verified = verified;
    state.coreConfig.livenessOnly = livenessOnly;
    state.coreConfig.note = note;
    savePass3State();
    saveLivePrefs();
    renderCoreConnect();
    showToast(verified
      ? "Verified " + check.value + ". This page still uses its own daemon."
      : note);
  }

  function renderCoreConnect(preserveError) {
    const isCustom = state.coreConfig.mode === "custom";
    const bundledBtns = [$("coreBundledBtn"), $("settingsCoreBundledBtn")].filter(Boolean);
    const customBtns = [$("coreCustomBtn"), $("settingsCoreCustomBtn")].filter(Boolean);
    const bundledPanes = [$("coreBundledPane"), $("settingsCoreBundledPane")].filter(Boolean);
    const customPanes = [$("coreCustomPane"), $("settingsCoreCustomPane")].filter(Boolean);
    const statusTags = [$("coreModeStatusTag"), $("settingsCoreModeStatusTag")].filter(Boolean);
    const uthBadge = $("uthCoreBadge");
    const inputs = [$("customCoreEndpoint"), $("settingsCustomCoreEndpoint")].filter(Boolean);
    const customStatuses = [$("coreCustomStatus"), $("settingsCoreCustomStatus")].filter(Boolean);

    bundledBtns.forEach((btn) => {
      btn.classList.toggle("is-active", !isCustom);
      btn.setAttribute("aria-checked", String(!isCustom));
    });
    customBtns.forEach((btn) => {
      btn.classList.toggle("is-active", isCustom);
      btn.setAttribute("aria-checked", String(isCustom));
    });
    bundledPanes.forEach((pane) => { pane.style.display = isCustom ? "none" : "block"; });
    customPanes.forEach((pane) => { pane.style.display = isCustom ? "block" : "none"; });
    inputs.forEach((inp) => {
      if (document.activeElement !== inp) {
        inp.value = state.coreConfig.endpoint || "";
      }
    });

    const tagText = !isCustom
      ? "Bundled fw-core"
      : state.coreConfig.verified ? "Custom · Verified, not active"
      : state.coreConfig.livenessOnly ? "Custom · Reachable" : "Custom · Unverified";
    // Green is for the core this page uses. A verified custom core is reachable, not in use.
    const customCls = state.coreConfig.verified ? "tag mono" : "tag amber mono";
    const tagCls = isCustom ? customCls : "tag ok mono";
    statusTags.forEach((tag) => {
      tag.textContent = tagText;
      tag.className = tagCls;
    });
    if (uthBadge) {
      uthBadge.textContent = tagText;
      uthBadge.className = tagCls;
    }
    if (!preserveError) {
      customStatuses.forEach((customStatus) => {
        if (state.coreConfig.verified && state.coreConfig.endpoint) {
          customStatus.className = "core-status-msg is-ok";
          customStatus.textContent = [
            "Verified, not active",
            state.coreConfig.endpoint,
            state.coreConfig.note || "health check passed",
            "This page still uses its own daemon."
          ].join(" · ");
        } else if (state.coreConfig.livenessOnly) {
          customStatus.className = "core-status-msg";
          customStatus.textContent = state.coreConfig.endpoint + " · " + state.coreConfig.note;
        } else {
          customStatus.className = "core-status-msg" + (state.coreConfig.note ? " is-error" : "");
          customStatus.textContent = state.coreConfig.note ||
            "Enter a local daemon URL (http/ws/unix) or absolute binary path, then click Verify.";
        }
      });
    }
  }

  function setEncryptionMode(nextMode, silent) {
    if (!ENCRYPTION_META[nextMode]) return;
    state.encryptionMode = nextMode;
    savePass3State();
    renderEncryptionPanel();
    if (!silent) {
      showToast(nextMode === "none"
        ? "Warning: Local Plaintext selected (unencrypted at rest)"
        : "Encryption-at-Rest set to " + ENCRYPTION_META[nextMode].label);
    }
  }

  function renderEncryptionPanel() {
    const mode = ENCRYPTION_META[state.encryptionMode] ? state.encryptionMode : "keychain";
    const meta = ENCRYPTION_META[mode];
    const tag = $("encActiveTag");
    const led = $("encStatusLed");
    const warn = $("encryptionNoneWarning");
    if (tag) {
      tag.textContent = meta.label;
      tag.className = "tag mono " + meta.tagClass;
    }
    if (led) {
      led.className = "led " + meta.ledClass;
    }
    if (warn) {
      warn.classList.toggle("is-visible", mode === "none");
    }
    document.querySelectorAll("[data-enc-mode]").forEach((btn) => {
      const m = btn.getAttribute("data-enc-mode");
      const active = m === mode;
      btn.classList.toggle("is-active", active && m !== "none");
      btn.classList.toggle("is-danger-active", active && m === "none");
      btn.setAttribute("aria-checked", String(active));
    });
  }

  function getDelegationSummary() {
    const meta = DELEGATION_MODES[state.delegation.mode] || DELEGATION_MODES.off;
    if (!state.delegation.enabled || state.delegation.mode === "off") {
      return {
        pillText: "Auto-Delegate: Off · 1x",
        dispatchText: "Off · Single agent (1 stream)",
        kpiSub: "Single agent · 0 fan-out",
        meta
      };
    }
    const streamShort = formatStreamsShort(state.delegation.maxStreams);
    const streamLong = formatStreamsLabel(state.delegation.maxStreams);
    return {
      pillText: "Auto-Delegate: " + meta.short + " · " + streamShort,
      dispatchText: meta.label + " (max " + streamLong + ")",
      kpiSub: meta.short + " · cap " + streamShort,
      meta
    };
  }

  function renderDelegation() {
    const d = state.delegation;
    const isOn = d.enabled && d.mode !== "off";
    const meta = DELEGATION_MODES[d.mode] || DELEGATION_MODES.off;
    const sum = getDelegationSummary();

    // Settings card
    if ($("settingsAlwaysDelegate")) {
      $("settingsAlwaysDelegate").setAttribute("aria-checked", String(d.always === true));
      $("settingsAlwaysDelegate").disabled = !isOn;
    }
    if ($("settingsAutoDelegateToggle")) {
      $("settingsAutoDelegateToggle").setAttribute("aria-checked", String(isOn));
    }
    if ($("composerDelegateMasterToggle")) {
      $("composerDelegateMasterToggle").setAttribute("aria-checked", String(isOn));
    }
    if ($("settingsDelegateDesc")) {
      $("settingsDelegateDesc").textContent = isOn
        ? meta.label + " · up to " + formatStreamsLabel(d.maxStreams) + " · " + formatAgentCountShort(d.agentCount)
        : "Off · Single agent execution (1 stream)";
    }
    if ($("settingsStreamsTag")) {
      $("settingsStreamsTag").textContent = isOn ? formatStreamsLabel(d.maxStreams) : "1 stream (Off)";
    }
    if ($("settingsAgentCountTag")) {
      $("settingsAgentCountTag").textContent = formatAgentCountLabel(d.agentCount);
    }
    if ($("composerAgentCountStatus")) {
      $("composerAgentCountStatus").textContent = formatAgentCountLabel(d.agentCount);
    }
    if ($("settingsStreamsGrid")) {
      $("settingsStreamsGrid").classList.toggle("is-dimmed", !isOn);
    }
    if ($("composerStreamsGrid")) {
      $("composerStreamsGrid").classList.toggle("is-dimmed", !isOn);
    }
    if ($("settingsAgentsGrid")) {
      $("settingsAgentsGrid").classList.toggle("is-dimmed", !isOn);
    }
    if ($("composerAgentsGrid")) {
      $("composerAgentsGrid").classList.toggle("is-dimmed", !isOn);
    }

    if ($("orchDelegate")) $("orchDelegate").textContent = sum.pillText + " ▾";
    // Sync numeric inputs for Parallel Streams & Agent Count
    [$("settingsStreamsInput"), $("composerStreamsInput"), $("orchDelegateStreams")].forEach(input => {
      syncStreamInput(input, d.maxStreams);
    });
    [$("settingsAgentCountInput"), $("composerAgentCountInput")].forEach((inp) => {
      if (!inp) return;
      const ac = normalizeAgentCount(d.agentCount);
      if (ac === "auto") {
        if (document.activeElement !== inp) inp.value = "";
        inp.placeholder = "Auto";
      } else if (ac === "unlimited") {
        if (document.activeElement !== inp) inp.value = "";
        inp.placeholder = "∞";
      } else {
        if (document.activeElement !== inp) inp.value = String(ac);
        inp.placeholder = "Auto";
      }
    });

    // Sync all mode buttons (Settings radio cards, Fleet segmented, Composer popover)
    document.querySelectorAll("[data-del-mode]").forEach((btn) => {
      const m = btn.getAttribute("data-del-mode");
      const active = m === d.mode;
      btn.classList.toggle("is-active", active);
      if (btn.getAttribute("role") === "radio") {
        btn.setAttribute("aria-checked", String(active));
      } else {
        btn.setAttribute("aria-pressed", String(active));
      }
    });

    // Sync all stream preset buttons
    document.querySelectorAll("[data-del-streams]").forEach((btn) => {
      const val = btn.getAttribute("data-del-streams");
      const active = val === d.maxStreams;
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    // Sync all agent count preset buttons
    document.querySelectorAll("[data-del-agents]").forEach((btn) => {
      const val = btn.getAttribute("data-del-agents");
      const ac = normalizeAgentCount(d.agentCount);
      const active = (val === "auto" && ac === "auto")
        || (val === "unlimited" && ac === "unlimited")
        || (typeof ac === "number" && Number(val) === ac);
      btn.classList.toggle("is-active", active);
      btn.setAttribute("aria-pressed", String(active));
    });

    // Pro Composer pill
    const pill = $("composerDelegatePill");
    if (pill) {
      pill.classList.toggle("is-smart", d.mode === "smart");
      pill.classList.toggle("is-full", d.mode === "full");
      $("composerDelegateLabel").textContent = sum.pillText;
      $("composerDelegateLed").className = "led " + (d.mode === "full" ? "amber" : d.mode === "smart" ? "accent" : "");
    }

    // Pro Fleet strip
    if ($("fleetDelegateTitle")) {
      $("fleetDelegateTitle").textContent = meta.fleetTitle;
      $("fleetDelegateSub").textContent = isOn
        ? "Max parallel streams: " + formatStreamsLabel(d.maxStreams) + " · " + formatAgentCountLabel(d.agentCount) + " · Ready"
        : "Single agent sequential mode · Zero fan-out";
      $("fleetDelegateLed").className = "led " + (d.mode === "full" ? "amber" : d.mode === "smart" ? "accent" : "");
    }
    const syncedAgents = getEffectiveAgentCount(d.agentCount);
    if (state.prioritization && state.prioritization.parallelAgents !== syncedAgents) {
      state.prioritization.parallelAgents = syncedAgents;
      if (typeof renderPrioritizationPanel === "function") renderPrioritizationPanel();
    }
  }

  const MAX_USAGE_STORAGE_KEY = "fw_demo_maximize_usage_v1";
  let maxUsageRevision = 0;
  let confirmedMaxUsage; // undefined until read, null for an absent daemon setting
  let maxUsagePhase = "loading";
  let maxUsageDeviceSaved = false;

  function maxUsageLive() {
    return !(window.fwDemoActive?.() || window.FW_DEMO || window.FWX_DEMO) && /^https?:$/.test(window.location.protocol);
  }

