  function renderDefaultFleetHubLive(data) {
    if (!data || typeof data !== "object") return;
    const fleetNodes = (data.fleet && Array.isArray(data.fleet.nodes)) ? data.fleet.nodes : [];
    const onlineNodes = fleetNodes.filter((n) => n && n.online);
    const svcs = data.services || {};
    const gq = data.gate_queue || {};
    const running = Array.isArray(gq.running) ? gq.running : [];
    const queued = Array.isArray(gq.queued) ? gq.queued : [];
    const wtInfo = fwNormalizeWorktrees(data.worktrees);
    const worktrees = wtInfo.items || [];
    const { visible: prs, summary, conflicts } = openPrView(data.open_prs);
    const prOk = !!data.open_prs?.ok;

    // Build live Active Agents & Sessions items
    const agentRows = [];
    if (svcs.t3_code) {
      agentRows.push({
        title: "T3 Code Orchestrator",
        sub: svcs.t3_code.up ? ("Port 3773 · " + (svcs.t3_code.latency_ms != null ? (svcs.t3_code.latency_ms + "ms") : "reachable")) : "Offline (:3773)",
        tag: svcs.t3_code.up ? "Live" : "Off",
        tagClass: svcs.t3_code.up ? "ok" : ""
      });
    }
    if (running.length > 0) {
      running.slice(0, 2).forEach((r) => {
        const elap = r.elapsed_s != null ? fmtDurShort(r.elapsed_s) : "running";
        agentRows.push({
          title: "Auto-Test PR #" + r.pr,
          sub: (r.runner_host || "local") + " · " + elap + (queued.length > 0 ? (" · " + queued.length + " queued") : ""),
          tag: "Running",
          tagClass: "accent"
        });
      });
    }
    if (svcs.bonsai && svcs.bonsai.up) {
      agentRows.push({
        title: "Bonsai 27B Local",
        sub: "Local GPU · " + (svcs.bonsai.latency_ms != null ? (svcs.bonsai.latency_ms + "ms") : "ready"),
        tag: "Ready",
        tagClass: "ok"
      });
    }
    if (worktrees.length > 0 && agentRows.length < 4) {
      agentRows.push({
        title: (wtInfo.total ?? worktrees.length) + (wtInfo.partial ? "+ Active Worktrees" : " Active Worktrees"),
        sub: wtInfo.partial ? "Partial worktree scan — some roots unavailable" : (queued.length > 0 ? (queued.length + " queued for Quality Checks") : "Isolated agent checkouts"),
        tag: wtInfo.partial ? "Partial" : "Synced",
        tagClass: wtInfo.partial ? "amber" : ""
      });
    }
    const activeAgentsCount = (data && data.active_agents && typeof data.active_agents.count === "number") ? data.active_agents.count :
      (svcs.t3_code && svcs.t3_code.up ? 1 : 0) +
      (svcs.bonsai && svcs.bonsai.up ? 1 : 0) +
      (svcs.ollama && svcs.ollama.up ? 1 : 0) +
      running.length;

    const devCount = onlineNodes.length;
    const devWord = devCount === 1 ? "device" : "devices";
    const agentWord = activeAgentsCount === 1 ? "active agent" : "active agents";
    const reviews = prOk ? "PRs · " + summary : "reviews loading";
    const summaryFull = devCount + " " + devWord + " · " + activeAgentsCount + " " + agentWord + " · " + reviews;
    const summaryCompact = devCount + " " + devWord + " · " + activeAgentsCount + " active · " + reviews;

    if ($("orbCalmSummaryText")) $("orbCalmSummaryText").textContent = summaryFull;
    if ($("dfhSummaryTag")) $("dfhSummaryTag").textContent = summaryCompact;
    if ($("dfhMinSummary")) $("dfhMinSummary").textContent = summaryFull;
    if ($("dfhDevicesCountTag")) {
      $("dfhDevicesCountTag").textContent = devCount + " online";
      $("dfhDevicesCountTag").className = "tag mono " + (devCount > 0 ? "ok" : "amber");
    }
    if ($("dfhAgentsCountTag")) {
      $("dfhAgentsCountTag").textContent = activeAgentsCount + " active";
      $("dfhAgentsCountTag").className = "tag mono " + (activeAgentsCount > 0 ? "accent" : "");
    }
    if ($("dfhPendingCountTag")) {
      $("dfhPendingCountTag").textContent = prOk ? summary : "—";
      $("dfhPendingCountTag").className = "tag mono " + (conflicts.length ? "danger" : prs.length ? "amber" : "ok");
    }
    if ($("obPillarDevicesTag")) $("obPillarDevicesTag").textContent = devCount + " online";
    if ($("obPillarAgentsTag")) $("obPillarAgentsTag").textContent = activeAgentsCount + " active";
    if ($("obPillarReviewsTag")) $("obPillarReviewsTag").textContent = prOk ? summary : "Live";

    // Render Connected Devices column
    const devList = $("dfhDevicesList");
    if (devList) {
      const toggle = $("dfhDevicesToggle");
      toggle.hidden = fleetNodes.length <= DEFAULT_VISIBLE_DEVICES;
      if (toggle.hidden) toggle.setAttribute("aria-expanded", "false");
      if (fleetNodes.length === 0) {
        updateHubList(devList, '<div class="live-empty-note">No tailnet devices reported.</div>');
      } else {
        const sortedNodes = fleetNodes.slice().sort((a, b) => {
          if (a.is_self && !b.is_self) return -1;
          if (!a.is_self && b.is_self) return 1;
          return (b.online ? 1 : 0) - (a.online ? 1 : 0);
        });
        const hw = data.hardware || {};
        const deviceRow = (n) => {
          const name = (n.host || "Host") + (n.is_self ? " (Local)" : "");
          const sub = n.is_self
            ? ("Primary · RAM " + fmtPctOrUnknown(hw.ram && hw.ram.used_pct) + " · CPU " + fmtPctOrUnknown(hw.cpu_pct))
            : ((n.os || "peer") + " · " + (n.ip || "tailnet"));
          const badge = n.online ? (n.is_self ? "Active" : "Online") : "Offline";
          const cls = n.online ? "ok" : "";
          return '<div class="dfh-item">' +
            '<div class="dfh-item-main">' +
              '<span class="dfh-item-title">' + escapeHtml(name) + '</span>' +
              '<span class="dfh-item-sub">' + escapeHtml(sub) + '</span>' +
            '</div>' +
            '<span class="tag ' + cls + ' mono">' + escapeHtml(badge) + '</span>' +
          '</div>';
        };
        function showDevices(expanded) {
          const visible = expanded ? sortedNodes : sortedNodes.slice(0, DEFAULT_VISIBLE_DEVICES);
          updateHubList(devList, visible.map(deviceRow).join(""));
          toggle.setAttribute("aria-expanded", String(expanded));
          toggle.textContent = expanded ? "Show fewer devices" : "Show all " + sortedNodes.length + " devices";
        }
        toggle.onclick = () => showDevices(toggle.getAttribute("aria-expanded") !== "true");
        showDevices(toggle.getAttribute("aria-expanded") === "true");
      }
    }

    // Render Active Agents & Sessions column
    const agList = $("dfhAgentsList");
    if (agList) {
      if (agentRows.length === 0) {
        updateHubList(agList, '<div class="live-empty-note">No active local services or gate runners.</div>');
      } else {
        updateHubList(agList, agentRows.slice(0, 4).map((a) =>
          '<div class="dfh-item">' +
            '<div class="dfh-item-main">' +
              '<span class="dfh-item-title">' + escapeHtml(a.title) + '</span>' +
              '<span class="dfh-item-sub">' + escapeHtml(a.sub) + '</span>' +
            '</div>' +
            '<span class="tag ' + a.tagClass + ' mono">' + escapeHtml(a.tag) + '</span>' +
          '</div>'
        ).join(""));
      }
    }

    // Render Pending Reviews column (read-only live PR links)
    const revList = $("workOpenPrsList") ? null : $("dfhReviewsList");
    if (revList) {
      if (!prOk) {
        updateHubList(revList, '<div class="live-empty-note">Fetching open PRs from GitHub…</div>');
      } else if (prs.length === 0) {
        updateHubList(revList, '<div class="live-empty-note">No open PRs with activity in the last 24 hours.</div>');
      } else {
        const runSet = {};
        running.forEach((r) => { runSet[String(r.pr)] = true; });
        updateHubList(revList, prs.slice(0, Math.max(conflicts.length, 4)).map((pr) => {
          const m = String(pr.mergeable || "UNKNOWN").toUpperCase();
          const statusSub = m === "CONFLICTING" ? "Needs rebase (conflict)" : runSet[String(pr.number)]
            ? "Auto-Tests running" : pr.isDraft ? "Draft PR · " + m : m;
          const href = safeHttpUrl(pr.url);
          return '<div class="dfh-item">' +
            '<div class="dfh-item-main">' +
              '<span class="dfh-item-title">#' + escapeHtml(pr.number) + ' ' + escapeHtml(pr.title || "") + '</span>' +
              '<span class="dfh-item-sub">' + escapeHtml(statusSub) + '</span>' +
            '</div>' +
            '<div class="dfh-item-actions">' +
              '<a class="mini-btn is-accent" href="' + escapeHtml(href) + '" target="_blank" rel="noopener noreferrer">View</a>' +
            '</div>' +
          '</div>';
        }).join(""));
      }
    }
  }

  function syncPlainEnglishLabels(mode) {
    const isPlain = (mode === "default" || mode === "vibe");
    document.querySelectorAll("[data-plain-label][data-tech-label]").forEach((el) => {
      const next = isPlain ? el.getAttribute("data-plain-label") : el.getAttribute("data-tech-label");
      if (next) el.textContent = next;
    });
  }

  function applyOrbitDensity(density, opts) {
    const valid = density === "detailed" ? "detailed" : "calm";
    state.orbitDensity = valid;
    if (opts && opts.manual) {
      state.orbitDensityManual = true;
    }
    const isCalm = valid === "calm";
    const stageShell = $("orbStageShell");
    if (stageShell) {
      stageShell.classList.toggle("is-calm-density", isCalm);
      stageShell.setAttribute("data-orb-density", valid);
    }
    const pillBtn = $("orb-btn-density");
    if (pillBtn) {
      pillBtn.classList.toggle("is-calm", isCalm);
      pillBtn.setAttribute("aria-pressed", String(isCalm));
    }
    const pillLbl = $("orb-density-label");
    if (pillLbl) {
      pillLbl.textContent = isCalm ? "Calm" : "Detailed";
    }
    document.querySelectorAll("[data-set-orbit-density]").forEach((btn) => {
      const match = btn.getAttribute("data-set-orbit-density") === valid;
      btn.classList.toggle("is-active", match);
      btn.setAttribute("aria-pressed", String(match));
    });
    if (orbitEngine && typeof orbitEngine.setDensity === "function") {
      orbitEngine.setDensity(valid);
    }
    if (!opts || !opts.skipSave) {
      saveLivePrefs();
    }
  }

  function closeFwTip() {
    const pop = $("fwTipPopover");
    if (pop) {
      pop.classList.remove("is-open");
      pop.setAttribute("aria-hidden", "true");
    }
    if (activeTipTrigger) {
      activeTipTrigger.setAttribute("aria-expanded", "false");
      activeTipTrigger = null;
    }
  }

  function openFwTip(triggerEl, key) {
    const pop = $("fwTipPopover");
    const info = FW_GLOSSARY_TIPS[key];
    if (!pop || !info || !triggerEl) return;
    if (activeTipTrigger === triggerEl && pop.classList.contains("is-open")) {
      closeFwTip();
      return;
    }
    closeTransientMenus();
    activeTipTrigger = triggerEl;
    triggerEl.setAttribute("aria-expanded", "true");
    if ($("fwTipTitle")) $("fwTipTitle").textContent = info.title;
    if ($("fwTipBody")) $("fwTipBody").textContent = info.body;
    pop.classList.add("is-open");
    pop.setAttribute("aria-hidden", "false");

    const rect = triggerEl.getBoundingClientRect();
    const popW = Math.min(300, window.innerWidth - 24);
    pop.style.width = popW + "px";
    const popH = pop.offsetHeight || 120;
    let left = rect.left + rect.width / 2 - popW / 2;
    left = Math.max(12, Math.min(left, window.innerWidth - popW - 12));
    let top = rect.bottom + 8;
    if (top + popH > window.innerHeight - 12) {
      top = Math.max(12, rect.top - popH - 8);
    }
    pop.style.left = Math.round(left) + "px";
    pop.style.top = Math.round(top) + "px";
  }

  function openGlossaryModal() {
    closeFwTip();
    const bd = $("glossaryBackdrop");
    if (bd) window.__fwOpenRightDrawer?.("guide");
  }

  function closeGlossaryModal() {
    const bd = $("glossaryBackdrop");
    if (bd && !bd.hidden) window.__fwCloseRightDrawer?.();
  }

  function initPass13Ux() {
    if ($("orb-btn-density")) {
      $("orb-btn-density").addEventListener("click", (e) => {
        e.stopPropagation();
        const next = state.orbitDensity === "calm" ? "detailed" : "calm";
        applyOrbitDensity(next, { manual: true });
        showToast("Orbis set to " + (next === "calm" ? "Calm (At-a-Glance)" : "Detailed (Full Telemetry)"));
      });
    }

    document.querySelectorAll("[data-set-orbit-density]").forEach((btn) => {
      btn.addEventListener("click", () => {
        const next = btn.getAttribute("data-set-orbit-density") === "detailed" ? "detailed" : "calm";
        applyOrbitDensity(next, { manual: true });
        showToast("Orbis set to " + (next === "calm" ? "Calm" : "Detailed"));
      });
    });

    document.querySelectorAll("[data-compare-mode]").forEach((row) => {
      row.addEventListener("click", () => {
        const nextMode = row.getAttribute("data-compare-mode");
        if (nextMode) applyMode(nextMode);
      });
    });

    document.addEventListener("click", (e) => {
      const tipBtn = e.target.closest(".fw-help-btn[data-fw-tip]");
      if (tipBtn) {
        e.preventDefault();
        e.stopPropagation();
        openFwTip(tipBtn, tipBtn.getAttribute("data-fw-tip"));
        return;
      }
      const pop = $("fwTipPopover");
      if (pop && pop.classList.contains("is-open") && !pop.contains(e.target)) {
        closeFwTip();
      }
    });

    if ($("fwTipCloseBtn")) {
      $("fwTipCloseBtn").addEventListener("click", (e) => {
        e.stopPropagation();
        closeFwTip();
      });
    }
    if ($("fwTipOpenGlossaryBtn")) {
      $("fwTipOpenGlossaryBtn").addEventListener("click", (e) => {
        e.stopPropagation();
        openGlossaryModal();
      });
    }
    function applyHelpTipsVisibility(hidden) {
      document.body.classList.toggle("fw-hide-help-tips", !!hidden);
      try { localStorage.setItem("fw_hide_help_tips_v1", hidden ? "1" : "0"); } catch (_) {}
      const sw = $("settingsHelpTipsSwitch");
      if (sw) sw.setAttribute("aria-checked", String(!hidden));
    }
    try {
      if (localStorage.getItem("fw_hide_help_tips_v1") === "1") document.body.classList.add("fw-hide-help-tips");
    } catch (_) {}
    if ($("fwTipHideAllBtn")) {
      $("fwTipHideAllBtn").addEventListener("click", (e) => {
        e.stopPropagation();
        closeFwTip();
        applyHelpTipsVisibility(true);
        if (typeof showToast === "function") showToast("All ? help icons hidden (re-enable in Settings)");
      });
    }
    // Inject "Show ? Help Icons" switch into Settings -> General so user can turn them back on anytime
    const genPanel = document.querySelector('[data-settings-panel="general"] .stack, [data-settings-panel="general"]');
    if (genPanel && !$("settingsHelpTipsSwitch")) {
      const row = document.createElement("div");
      row.className = "switch-row";
      row.style.cssText = "margin-top:8px;";
      const showNow = !document.body.classList.contains("fw-hide-help-tips");
      row.innerHTML = '<div style="min-width:0;flex:1;"><div class="switch-label">Show ? Help Icons</div><div class="switch-sub">Display quick-guide ' +
        '? buttons on panels and header</div></div><button class="hw-toggle" id="settingsHelpTipsSwitch" type="button" role="switch" aria-checked="' + showNow +
          '" aria-label="Show ? Help Icons"></button>';
      genPanel.appendChild(row);
      const sw = $("settingsHelpTipsSwitch");
      if (sw) sw.addEventListener("click", () => {
        const nextHidden = !document.body.classList.contains("fw-hide-help-tips");
        applyHelpTipsVisibility(nextHidden);
        if (typeof showToast === "function") showToast(nextHidden ? "All ? help icons hidden" : "? help icons shown");
      });
    }

    if ($("openGlossaryBtn")) {
      $("openGlossaryBtn").addEventListener("click", openGlossaryModal);
    }
    if ($("settingsOpenGlossaryBtn")) {
      $("settingsOpenGlossaryBtn").addEventListener("click", () => {
        if ($("settingsBackdrop")) $("settingsBackdrop").classList.remove("is-open");
        openGlossaryModal();
      });
    }
    if ($("closeGlossaryBtn")) {
      $("closeGlossaryBtn").addEventListener("click", closeGlossaryModal);
    }
    if ($("glossaryDoneBtn")) {
      $("glossaryDoneBtn").addEventListener("click", closeGlossaryModal);
    }
    if ($("glossaryBackdrop")) {
      $("glossaryBackdrop").addEventListener("click", (e) => {
        if (e.target === $("glossaryBackdrop")) closeGlossaryModal();
      });
    }
    if ($("glossaryReplayTourBtn")) {
      $("glossaryReplayTourBtn").addEventListener("click", () => {
        closeGlossaryModal();
        openOnboardingModal(state.mode);
      });
    }

    document.addEventListener("keydown", (e) => {
      if (dismissOnEscape(e, $("glossaryBackdrop"))) {
        closeGlossaryModal();
      }
    });
  }

