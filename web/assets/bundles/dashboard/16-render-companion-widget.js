  function renderCompanionWidget() {
    const card = $("companionCard");
    const enabled = !!state.companionEnabled;
    if (card) {
      card.classList.toggle("is-hidden", !enabled);
    }
    if ($("settingsCompanionToggle")) {
      $("settingsCompanionToggle").setAttribute("aria-checked", String(enabled));
    }
    const nudge = $("sakuraCompanionNudge");
    if (nudge) {
      nudge.classList.toggle("is-visible", state.themeId === "sakura-anime" && !enabled);
    }
    document.querySelectorAll("[data-companion-avatar]").forEach((btn) => {
      const isAct = btn.getAttribute("data-companion-avatar") === state.companionAvatar;
      btn.classList.toggle("is-active", isAct);
      btn.setAttribute("aria-pressed", String(isAct));
    });
    const customUrl = readCustomCompanionAvatarUrl();
    if ($("settingsClearCompanionAvatarBtn")) {
      $("settingsClearCompanionAvatarBtn").style.display = customUrl ? "inline-flex" : "none";
    }
    if ($("settingsCompanionAvatarFileStatus")) {
      $("settingsCompanionAvatarFileStatus").textContent = customUrl
        ? "Custom local avatar active (browser-only)"
        : "Optional local custom avatar (≤ 512 KiB)";
    }
    if ($("settingsCompanionNameInput") && document.activeElement !== $("settingsCompanionNameInput")) {
      $("settingsCompanionNameInput").value = state.companionName || "Mika";
    }
    if ($("settingsCompanionPersonaInput") && document.activeElement !== $("settingsCompanionPersonaInput")) {
      $("settingsCompanionPersonaInput").value = state.companionPersona || "";
    }

    const moodInfo = computeCompanionMood(liveData);
    const cname = state.companionName || "Mika";
    if ($("companionHeaderName")) $("companionHeaderName").textContent = cname;
    if ($("companionMoodLed")) $("companionMoodLed").className = "led " + moodInfo.ledClass;
    if ($("companionMoodBadge")) {
      $("companionMoodBadge").textContent = moodInfo.badge;
      $("companionMoodBadge").className = "tag mono " + moodInfo.tagClass;
    }
    if ($("companionMoodLine")) $("companionMoodLine").textContent = moodInfo.line;
    if ($("companionMinSummary")) $("companionMinSummary").textContent = moodInfo.badge + " · " + moodInfo.line;
    if ($("companionPersonaLine")) {
      $("companionPersonaLine").textContent = state.companionPersona || "Calm co-pilot · cheers wins, flags quota holds";
    }
    const frame = $("companionAvatarFrame");
    if (frame) {
      if (state.companionAvatar === "custom" && customUrl) {
        frame.innerHTML = '<img src="' + escapeHtml(customUrl) + '" alt="' + escapeHtml(cname) + ' avatar">';
      } else {
        frame.innerHTML = getCompanionAvatarSvg(state.companionAvatar || "sakura", moodInfo.mood);
      }
    }

    const logEl = $("companionChatLog");
    if (logEl) {
      if (!companionChatHistory.length) {
        companionChatHistory.push({
          role: "bot",
          text: "Hi! I'm " + cname + ". Ask me about quota, CORE queue, RAM, or fleet status anytime — 100% local."
        });
      }
      logEl.innerHTML = companionChatHistory.slice(-8).map((m) =>
        '<div class="companion-msg ' + (m.role === "user" ? "is-user" : "is-bot") + '">' + escapeHtml(m.text) + '</div>'
      ).join("");
      logEl.scrollTop = logEl.scrollHeight;
    }
  }
  const STALE_PR_WINDOW_MS = 24 * 60 * 60 * 1000;
  function openPrView(snapshot) {
    const items = Array.isArray(snapshot) ? snapshot : snapshot?.items;
    const cutoff = Date.now() - STALE_PR_WINDOW_MS;
    const recent = [], conflicts = [], clean = [];
    for (const pr of Array.isArray(items) ? items : []) {
      if (!pr) continue;
      const updated = Date.parse(pr.updatedAt ?? pr.updated_at);
      const active = !Number.isFinite(updated) || updated >= cutoff;
      if (active) recent.push(pr);
      if (String(pr.mergeable).toUpperCase() === "CONFLICTING") conflicts.push(pr);
      else if (active) clean.push(pr);
    }
    const label = recent.length + " recent (24h)";
    const conflictLabel = conflicts.length + (conflicts.length === 1 ? " conflict" : " conflicts");
    const summary = label + (conflicts.length ? " · " + conflictLabel : "");
    return { recent, conflicts, visible: conflicts.concat(clean), label, conflictLabel, summary };
  }
  function buildCompanionLocalReply(userText) {
    const low = String(userText || "").trim().toLowerCase();
    const d = liveData || {};
    const provs = d.providers || {};
    const claude = provs.claude || {};
    const codex = provs.codex || {};
    const gemini = provs.gemini || {};
    const hw = d.hardware || {};
    const gq = d.gate_queue || {};
    const { summary } = openPrView(d.open_prs);
    const moodInfo = computeCompanionMood(d);

    if (/quota|claude|codex|gemini|pace|token/.test(low)) {
      const cStr = claude.ok ? ("Claude 5h " + fmtPctOrUnknown(claude.session_pct) + " / 7d " + fmtPctOrUnknown(claude.weekly_pct)) : "Claude unknown";
      const xStr = codex.ok ? ("Codex 7d " + fmtPctOrUnknown(codex.weekly_pct)) : "Codex unknown";
      const gStr = gemini.ok ? "Gemini OK" : "Gemini unknown";
      return cStr + " · " + xStr + " · " + gStr + ".";
    }
    if (/queue|core|gate|pr|test|build/.test(low)) {
      const gqAvail = Boolean(d.gate_queue) && gq.available !== false;
      if (!gqAvail) return "CORE gate unavailable · FW PRs · " + summary + ".";
      const run = Array.isArray(gq.running) ? gq.running : [];
      const q = Array.isArray(gq.queued) ? gq.queued : [];
      const runTxt = run.length ? ("Running PR #" + run[0].pr) : "CORE idle";
      return runTxt + " · " + q.length + " queued · FW PRs · " + summary + ".";
    }
    if (/ram|cpu|disk|host|memory|health|status|fleet/.test(low)) {
      const ramStr = hw.ram ? (hw.ram.used_pct + "% RAM (" + hw.ram.avail_gb + " GB free)") : "RAM unknown";
      const cpuStr = hw.cpu_pct != null ? (hw.cpu_pct + "% CPU") : "CPU unknown";
      return moodInfo.badge + " — " + ramStr + " · " + cpuStr + " · " + moodInfo.line;
    }
    return moodInfo.line + " (Persona: " + (state.companionPersona || "Calm co-pilot") + ")";
  }

  function handleCompanionChat(rawText) {
    const msg = String(rawText || "").trim();
    if (!msg) return;
    companionChatHistory.push({ role: "user", text: msg });
    companionChatHistory.push({ role: "bot", text: buildCompanionLocalReply(msg) });
    if (companionChatHistory.length > 20) companionChatHistory.splice(0, companionChatHistory.length - 20);
    renderCompanionWidget();
  }

  function applyFlashy(isFlashy, fromOrbit) {
    state.flashy = !!isFlashy;
    document.documentElement.setAttribute("data-visual", state.flashy ? "flashy" : "calm");
    $("settingsFlashyToggle").setAttribute("aria-checked", String(state.flashy));
    if (!fromOrbit && orbitEngine) {
      if (state.flashy) {
        orbitEngine.setMode("flashy");
        if (window.fwUxW3 && typeof window.fwUxW3.setViz === "function" && window.fwUxW3.state().viz !== "flashy") {
          window.fwUxW3.setViz("flashy", true);
        }
      } else if (orbitEngine.getMode() === "flashy") {
        orbitEngine.setMode("3d");
        if (window.fwUxW3 && typeof window.fwUxW3.setViz === "function" && window.fwUxW3.state().viz === "flashy") {
          window.fwUxW3.setViz("3d", true);
        }
      }
    }
    updateOrbitLauncherSummary();
    renderUnderTheHoodCard();
  }

  const FNV1A_OFFSET_BASIS = 2166136261;
  const FNV1A_PRIME = 16777619;
  function fwFastHashString(str) {
    let h = FNV1A_OFFSET_BASIS;
    const s = String(str || "");
    for (let i = 0; i < s.length; i++) {
      h ^= s.charCodeAt(i);
      h = Math.imul(h, FNV1A_PRIME);
    }
    return (h >>> 0).toString(36) + ":" + s.length;
  }
  function fwSliceFingerprint(val) {
    if (val == null) return "null";
    try {
      return fwFastHashString(JSON.stringify(val));
    } catch (_) {
      return String(Date.now());
    }
  }
  const liveRenderFp = {
    snapshot: "",
    overview: "",
    overviewStream: "",
    quotas: "",
    swimlanes: "",
    pipeline: "",
    safety: "",
    fleet: "",
    inbox: "",
    teamGate: ""
  };
  function invalidateLiveRenderFingerprints(scopeKey) {
    if (!scopeKey || scopeKey === "all") {
      Object.keys(liveRenderFp).forEach((k) => { liveRenderFp[k] = ""; });
      return;
    }
    liveRenderFp.snapshot = "";
    if (scopeKey === "overview") {
      liveRenderFp.overview = "";
      liveRenderFp.overviewStream = "";
      liveRenderFp.quotas = "";
      liveRenderFp.inbox = "";
    } else if (scopeKey === "quotas") {
      liveRenderFp.quotas = "";
      liveRenderFp.swimlanes = "";
      liveRenderFp.teamGate = "";
    } else if (scopeKey === "monitor") {
      liveRenderFp.quotas = "";
      liveRenderFp.pipeline = "";
      liveRenderFp.fleet = "";
    } else if (scopeKey === "fleet") {
      liveRenderFp.fleet = "";
      liveRenderFp.safety = "";
      liveRenderFp.teamGate = "";
    }
  }

  window.switchTab = switchTab;
  function switchTab(tabName) {
    let targetTab = tabName;
    let jumpSafety = false;
    if (targetTab === "chats" || targetTab === "overview") {
      targetTab = "overview";
    } else if (targetTab === "project" || targetTab === "timeline" || targetTab === "quotas") {
      targetTab = "quotas";
    } else if (targetTab === "orbit" || targetTab === "constellation") {
      targetTab = "constellation";
    } else if (targetTab === "monitor" || targetTab === "usage" || targetTab === "devices" || targetTab === "queues") {
      targetTab = "monitor";
      if (tabName === "devices") switchMonitorSub("machines");
      else if (tabName === "queues") switchMonitorSub("pipeline");
    } else if (targetTab === "safety") {
      targetTab = "fleet";
      jumpSafety = true;
      switchFleetSub("safety");
    } else if (targetTab === "pipeline") {
      targetTab = "monitor";
      switchMonitorSub("pipeline");
    }
    const navTabKey = targetTab === "overview" ? "chats" : (targetTab === "quotas" ? "project" : targetTab);
    state.tab = targetTab;
    document.querySelectorAll(".tab-panel").forEach((p) => {
      p.classList.toggle("is-active", p.id === "tab-" + targetTab);
    });
    document.querySelectorAll("[data-tab]").forEach((btn) => {
      const bt = btn.getAttribute("data-tab");
      btn.classList.toggle("is-active", bt === navTabKey || bt === targetTab);
    });
    if (jumpSafety) {
      window.requestAnimationFrame(() => {
        const el = [$("fleetSafetySimpleSection"), $("fleetSafetyProSection")].find((n) => n && n.offsetParent !== null);
        if (el) el.scrollIntoView({ behavior: "smooth", block: "start" });
      });
    }
    if (orbitEngine) {
      orbitEngine.setActive(targetTab === "constellation");
    }
    if (liveData) fwAfterPaint(() => {
      if (state.tab !== targetTab) return;
      if (targetTab === "overview") renderOverviewStatus(false);
      else if (targetTab === "quotas") renderQuotas(false);
      else if (targetTab === "fleet") renderFleet(false);
      else if (targetTab === "monitor") { renderQuotas(false); renderFleet(false); }
    });
    if ((targetTab === "fleet" || targetTab === "monitor") && typeof syncMachineCardDefaultPanes === "function") {
      window.requestAnimationFrame(() => syncMachineCardDefaultPanes(false));
    }
    try {
      window.dispatchEvent(new CustomEvent("fw-tab-change", { detail: { tab: targetTab } }));
    } catch (_) {}
    saveLivePrefs();
  }

  function updateOrbitLauncherSummary() {
    if (!orbitEngine) return;
    const sum = orbitEngine.getSummary();
    const onlineTag = $("orbitLauncherOnlineTag");
    if (onlineTag) {
      if (!sum.hasLiveData) {
        onlineTag.textContent = "—";
        onlineTag.className = "tag";
      } else {
        onlineTag.textContent = sum.online + "/" + sum.total + " ONLINE";
        onlineTag.className = "tag " + (sum.online === sum.total ? "ok" : (sum.online < 18 ? "danger" : "amber"));
      }
    }
    const modeNames = { "2d": "Orbit 2D", "3d": "Orbit 3D", flashy: "Orbit 3D Flashy" };
    const scNames = { normal: "All Live", catchup: "Providers", rag: "CORE Gate & PRs", hookblock: "Hooks & Safety", unknown: "Unknown ≠ 0%" };
    if ($("orbitLauncherModeVal")) $("orbitLauncherModeVal").textContent = modeNames[sum.mode] || "Orbit 3D";
    if ($("orbitLauncherFlowVal")) {
      const baseFlow = sum.flowText || "—";
      const streamsStr = sum.activeStreams != null ? (" · " + sum.activeStreams + " active") : "";
      $("orbitLauncherFlowVal").textContent = baseFlow + streamsStr;
    }
    if ($("orbitLauncherScenarioVal")) $("orbitLauncherScenarioVal").textContent = scNames[sum.scenario] || "All Live";
    if ($("orbitLauncherSub")) {
      const subParts = [];
      if (sum.hooksSummary) subParts.push(sum.hooksSummary);
      subParts.push(sum.autoOrbit ? "Auto-Orbis on" : "Manual Orbis");
      subParts.push("Unknown ≠ 0%");
      $("orbitLauncherSub").textContent = subParts.join(" · ");
    }
  }

  function switchMonitorSub(subName) {
    state.monitorSub = subName;
    document.querySelectorAll("[data-monitor-sub]").forEach((btn) => {
      btn.classList.toggle("is-active", btn.getAttribute("data-monitor-sub") === subName);
    });
    ["fleet-compute", "fleet-machines", "fleet-pipeline"].forEach((pid) => {
      const panel = $(pid);
      if (panel) panel.classList.toggle("is-active", pid === "fleet-" + subName);
    });
    if (subName === "machines" && typeof syncMachineCardDefaultPanes === "function") {
      window.requestAnimationFrame(() => syncMachineCardDefaultPanes(false));
    }
    saveLivePrefs();
  }
  window.switchMonitorSub = switchMonitorSub;

  function switchFleetSub(subName) {
    if (subName === "compute" || subName === "machines" || subName === "pipeline") {
      switchMonitorSub(subName);
      return;
    }
    state.fleetSub = subName;
    document.querySelectorAll("[data-fleet-sub]").forEach((btn) => {
      btn.classList.toggle("is-active", btn.getAttribute("data-fleet-sub") === subName);
    });
    document.querySelectorAll("#tab-fleet .fleet-subpanel").forEach((panel) => {
      panel.classList.toggle("is-active", panel.id === "fleet-" + subName);
    });
    if (subName === "skills") void window.fwRefreshSkills?.();
    if (subName === "coach") void window.fwCoachRefreshLessons?.();
    saveLivePrefs();
  }

