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

  // Keep exact serialized slices. A short hash collision can hide a changed reading.
  function fwSliceFingerprint(val) {
    try {
      return JSON.stringify(val);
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
    // The boot loader normalizes older preferences before calling us. Recover
    // newer keys here, without interpreting an explicit "overview" as Home.
    if (typeof prefsHydrating !== "undefined" && prefsHydrating) {
      tabName = readLivePrefs()?.tab || "home";
    }
    if (tabName === "settings" || tabName === "panels") {
      window.fwOpenSettings?.();
      return;
    }
    const routes = {
      now: "home", home: "home", chat: "overview", overview: "overview", chats: "overview",
      project: "quotas", timeline: "quotas", quotas: "quotas", work: "quotas", openPrs: "quotas", gateQueue: "quotas",
      orbit: "constellation", constellation: "constellation",
      system: "fleet", fleet: "fleet", safety: "fleet",
      monitor: "monitor", usage: "monitor", limits: "monitor",
      devices: "monitor", queues: "monitor", pipeline: "monitor"
    };
    const targetTab = Object.hasOwn(routes, tabName) ? routes[tabName] : "home";
    const navTabKey = { overview: "chats", quotas: "work", constellation: "fleet", monitor: "fleet" }[targetTab] || targetTab;
    const jumpSafety = tabName === "safety";
    if (jumpSafety) switchFleetSub("safety");
    if (targetTab === "monitor") {
      switchMonitorSub(tabName === "devices" ? "machines" :
        tabName === "queues" || tabName === "pipeline" ? "pipeline" : "compute");
    }
    document.querySelectorAll(".work-expanded").forEach(el => el.classList.remove?.("work-expanded"));
    if (tabName === "pipeline" || tabName === "queues" || tabName === "devices") {
      $("fleet-" + state.monitorSub)?.closest(".pro-only")?.classList.add("work-expanded");
    }
    state.tab = targetTab;
    document.querySelectorAll(".tab-panel").forEach((p) => {
      p.classList.toggle("is-active", p.id === "tab-" + targetTab);
    });
    document.querySelectorAll("[data-tab]").forEach((btn) => {
      const bt = btn.getAttribute("data-tab");
      btn.classList.toggle("is-active", bt === navTabKey);
    });
    if (targetTab === "home") renderHome(liveData);
    if (tabName === "openPrs") revealWorkTarget("workOpenPrsList");
    if (tabName === "gateQueue") revealWorkTarget("workCoreQueueList");
    if (jumpSafety) {
      window.requestAnimationFrame(() => {
        const pools = $("fwSafetyTeamGateDetails");
        if (pools) pools.open = true;
        const el = [pools, $("fleetSafetySimpleSection"), $("fleetSafetyProSection")].find((n) => n && n.offsetParent !== null);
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

  function renderHome(data) {
    if (state.tab !== "home" || !$("homeHealth")) return;
    const connected = data && !liveFetchErr && !liveUsingCachedSnapshot && !fwDemoActive();
    $("homeHealth").textContent = fwDemoActive() ? "Demo" : liveFetchErr ? "Disconnected" :
      connected ? "Daemon connected" : "Unknown";
    const active = connected && data.active_prompts;
    const gates = connected && data.gate_queue?.running;
    const count = rows => Array.isArray(rows) ? rows.length :
      Number.isInteger(rows) && rows >= 0 ? rows : "Unknown";
    $("homeJobs").textContent = "Prompts " + count(active) + " · Gates " + count(gates);
    const meters = Object.entries(connected && data.providers || {}).flatMap(([name, row]) => {
      if (!row?.ok) return [];
      const weekly = Number.isFinite(row.weekly_pct);
      const value = weekly ? row.weekly_pct : row.session_pct;
      return Number.isFinite(value) ? [name + " " + value + (weekly ? "% weekly" : "% session")] : [];
    });
    $("homeUsage").textContent = meters.join(" · ") || "Unknown";
    $("homeDecisions").textContent = connected && $("fwApprovalCount")?.textContent.trim() || "Unknown";
    if (typeof renderHomeCockpit === "function") renderHomeCockpit(data);
  }

  function syncWorkProjects() {
    const picker = $("workProjectScope");
    const api = window.FW_PROJECTS_API;
    if (!picker || !api) return;
    const current = $("fwProjectDetailView").classList.contains("fw-proj-hidden") ? "" :
      $("fwProjDetPrioBadge").querySelector("[data-project-priority]")?.dataset.projectPriority;
    const projects = api.list().filter(p => !p.archived || p.id === current);
    picker.replaceChildren(new Option("All projects", ""), ...projects.map(p => new Option(p.name, p.id)));
    picker.value = current || "";
    const pins = projects.filter(p => p.pinnedOverview && !p.archived);
    $("homeProjects").replaceChildren(...pins.map(p => {
      const link = document.createElement("button");
      link.type = "button";
      link.className = "chip-btn";
      link.textContent = p.name;
      link.onclick = () => api.open(p.id);
      return link;
    }));
    if (!pins.length) $("homeProjects").textContent = "No pinned projects";
  }

  function revealWorkTarget(id) {
    const target = document.getElementById(id);
    if (!target) return;
    for (let node = target; node; node = node.parentElement) {
      if (node.tagName === "DETAILS") node.open = true;
      const key = node.dataset.overviewBlock;
      if (key && state.overviewBlocks?.[key] === false) {
        state.overviewBlocks[key] = true;
        saveCustomization();
        renderCustomizeModal();
      }
      const minId = node.dataset.minId;
      if (minId && minimizedMap[minId]) toggleMinimizedBox(minId);
      node.classList.remove("overview-block-hidden", "panel-minimized", "is-minimized");
    }
    if (!target.hasAttribute("tabindex")) target.tabIndex = -1;
    target.focus({ preventScroll: true });
    target.scrollIntoView?.({ block: "center" });
  }

  function wireDestinations() {
    $("chatNew")?.addEventListener("click", () => window.fwStartNewChat());
    document.querySelectorAll("[data-system-route]").forEach(button => {
      button.addEventListener("click", () => {
        switchTab(button.dataset.systemRoute);
        const target = button.getAttribute("aria-controls");
        if (target) revealWorkTarget(target);
      });
    });
    document.querySelectorAll("[data-system-settings]").forEach(button => {
      button.addEventListener("click", () => {
        window.fwOpenSettings(button.dataset.systemSettings);
        if (button.dataset.systemSettings === "engine") {
          const card = $("fwEngineRagEngineGroup");
          window.fwSettingsSections?.reveal(card);
          window.requestAnimationFrame(() => card?.scrollIntoView?.({ block: "start" }));
        }
      });
    });
    const picker = $("workProjectScope");
    if (!picker) return;
    picker.addEventListener("change", () => {
      if (picker.value) window.FW_PROJECTS_API?.open(picker.value);
      else $("fwProjBackBtn").click();
    });
    // Cards, pinned links and the back button share the project editor's
    // actual selection, including projects with identical display names.
    const observer = new MutationObserver(syncWorkProjects);
    observer.observe($("fwProjDetPrioBadge"), { childList: true });
    observer.observe($("fwProjectDetailView"), { attributes: true, attributeFilter: ["class"] });
    window.addEventListener("fw:projects-updated", syncWorkProjects);
    window.addEventListener("DOMContentLoaded", syncWorkProjects, { once: true });
    syncWorkProjects();
    window.addEventListener("fw:live-connected", e => renderHome(e.detail));
    window.addEventListener("fw:live-disconnected", () => renderHome(null));
    new MutationObserver(() => renderHome(liveData)).observe($("fwApprovalCount"), { childList: true });
    document.querySelectorAll("[data-work-section]").forEach(btn => {
      btn.addEventListener("click", () => {
        const section = btn.dataset.workSection;
        const pipeline = section === "pipeline";
        switchTab(pipeline ? "pipeline" : "fleet");
        if (!pipeline) switchFleetSub(section);
        const panel = $("fleet-" + section);
        if (panel) {
          panel.closest(".pro-only")?.classList.add("work-expanded");
          panel.scrollIntoView?.({ block: "start" });
        }
      });
    });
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

  /* ── Home Quick Access Registry & Navigation (9 real destinations) ── */
  const HOME_QUICK_ACCESS = Object.freeze([
    { id: "chats", label: "Chats", desc: "Threads & prompts", icon: "M4 5h16v10H8l-4 4V5z" },
    { id: "fleet", label: "Fleet", desc: "Nodes & runners", icon: "M3 12h4l3-7 4 14 3-7h4" },
    { id: "usage", label: "Usage", desc: "Meters & limits", icon: "M4 19V5M4 19h16M8 15v-4M12 15V8M16 15v-6" },
    { id: "backlog", label: "Backlog", desc: "Staged & queued", icon: "M9 6h11M9 12h11M9 18h11M4 6h1M4 12h1M4 18h1" },
    { id: "schedules", label: "Schedules", desc: "Jobs & timers", icon: "M12 7v5l3 2M12 3a9 9 0 1 0 0 18 9 9 0 0 0 0-18z" },
    { id: "approvals", label: "Approvals", desc: "Pending inbox", icon: "M9 12l2 2 4-4M12 3l7 3v6c0 4.5-3 7.5-7 9-4-1.5-7-4.5-7-9V6l7-3z" },
    { id: "peers", label: "Peers", desc: "Sync & links", icon: "M8 12a3 3 0 1 0-6 0 3 3 0 0 0 6 0zm14 0a3 3 0 1 0-6 0 3 3 0 0 0 6 0zM8 12h8" },
    {
      id: "settings", label: "Settings", desc: "Themes & config",
      icon: "M12 9a3 3 0 1 0 0 6 3 3 0 0 0 0-6zm0-5v2m0 12v2M4 12h2m12 0h2M6.3 6.3l1.4 1.4m8.6 8.6 1.4 1.4m0-11.4-1.4 1.4m-8.6 8.6-1.4 1.4",
    },
    { id: "doctor", label: "Doctor", desc: "Host readiness", icon: "M12 4v16M4 12h16M7 7h10v10H7z" },
  ]);
  function navigateHomeTarget(targetId) {
    const reveal = (id, openDetails) => {
      const node = $(id);
      if (!node) return false;
      if (openDetails && node.tagName === "DETAILS") node.open = true;
      node.scrollIntoView?.({ behavior: "smooth", block: "start" });
      return true;
    };
    if (targetId === "openPrs" || targetId === "gateQueue") { switchTab(targetId); return true; }
    if (targetId === "chats" || targetId === "fleet" || targetId === "usage") { switchTab(targetId); return true; }
    if (targetId === "backlog") {
      switchTab("work");
      const panel = $("backlogPanel");
      if (!panel) return false;
      const isDefaultMode = state.mode === "default" || document.documentElement?.getAttribute?.("data-mode") === "default";
      if (isDefaultMode) panel.classList?.add?.("is-hc-revealed");
      panel.scrollIntoView?.({ behavior: "smooth", block: "start" });
      return true;
    }
    if (targetId === "schedules") {
      switchTab("fleet");
      if (typeof switchFleetSub === "function") switchFleetSub("schedules");
      return Boolean($("fleet-schedules"));
    }
    if (targetId === "approvals") { switchTab("work"); return reveal("fwApprovalInbox", true); }
    if (targetId === "peers") { switchTab("work"); return reveal("peerNodes", true) || reveal("overviewParallelLanesPanel", false); }
    if (targetId === "settings") {
      if (typeof window.fwOpenSettings === "function") { window.fwOpenSettings(); return true; }
      const btn = $("openSettingsBtn");
      if (btn) { btn.click(); return true; }
      return false;
    }
    if (targetId === "doctor") {
      if (typeof window.fwOnboardingCards?.openSetup === "function") { window.fwOnboardingCards.openSetup(); return true; }
      if (typeof window.fwOpenSettings === "function") { window.fwOpenSettings("general"); return true; }
      return false;
    }
    return false;
  }

