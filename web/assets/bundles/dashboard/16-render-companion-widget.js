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
      revealWorkTarget("backlogPanel");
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

